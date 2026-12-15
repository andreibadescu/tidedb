//! Client side of the node-to-node API: postcard over HTTP with timeouts and pooled
//! connections. Tests can cut a node off ("partition") by blocking addresses, and slow its
//! calls down.

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Debug, Clone, thiserror::Error)]
pub enum PeerError {
    #[error("peer {0} is unreachable: {1}")]
    Unreachable(String, String),
    #[error("peer {0} did not answer in time")]
    Timeout(String),
    #[error("peer {0} returned an error: {1}")]
    Remote(String, String),
}

pub struct Transport {
    http: reqwest::Client,
    /// `https` when calls use mutual TLS, else `http`.
    scheme: &'static str,
    blocked: RwLock<HashSet<String>>,
    /// Added before every call (tests only; zero otherwise).
    delay: RwLock<Duration>,
    /// Added before every call to one address (tests only; empty otherwise).
    delays_to: RwLock<HashMap<String, Duration>>,
}

impl Default for Transport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport {
    /// Calls peers over plain HTTP.
    pub fn new() -> Self {
        Self::with_tls(None)
    }

    /// Calls peers over mutual TLS with `tls` (see [`crate::tls::NodeTls::peer_client`]), or
    /// over plain HTTP with `None`. With TLS, a peer's certificate must name the host in the
    /// address dialled (from the seed list or gossip).
    pub fn with_tls(tls: Option<rustls::ClientConfig>) -> Self {
        let scheme = if tls.is_some() { "https" } else { "http" };
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tls.unwrap_or_else(crate::tls::plain_client_config))
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(1))
            .build()
            .expect("HTTP client builds");
        Self {
            http,
            scheme,
            blocked: RwLock::new(HashSet::new()),
            delay: RwLock::new(Duration::ZERO),
            delays_to: RwLock::new(HashMap::new()),
        }
    }

    /// Sends `req` to `path` on the peer at `addr` and decodes the reply.
    pub async fn call<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        addr: &str,
        path: &str,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, PeerError> {
        if self.blocked.read().unwrap().contains(addr) {
            return Err(PeerError::Unreachable(
                addr.into(),
                "blocked (simulated network partition)".into(),
            ));
        }
        let delay = (*self.delay.read().unwrap()).max(
            self.delays_to
                .read()
                .unwrap()
                .get(addr)
                .copied()
                .unwrap_or_default(),
        );
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let body = postcard::to_allocvec(req).expect("messages serialize");
        let send = self
            .http
            .post(format!("{}://{addr}{path}", self.scheme))
            .header("content-type", "application/octet-stream")
            .body(body)
            .send();
        let resp = match tokio::time::timeout(timeout, send).await {
            Err(_) => return Err(PeerError::Timeout(addr.into())),
            Ok(Err(e)) if e.is_timeout() => return Err(PeerError::Timeout(addr.into())),
            Ok(Err(e)) => return Err(PeerError::Unreachable(addr.into(), error_chain(&e))),
            Ok(Ok(r)) => r,
        };
        let status = resp.status();
        let bytes = match tokio::time::timeout(timeout, resp.bytes()).await {
            Err(_) => return Err(PeerError::Timeout(addr.into())),
            Ok(Err(e)) => return Err(PeerError::Unreachable(addr.into(), e.to_string())),
            Ok(Ok(b)) => b,
        };
        if !status.is_success() {
            return Err(PeerError::Remote(
                addr.into(),
                format!("{status}: {}", String::from_utf8_lossy(&bytes)),
            ));
        }
        postcard::from_bytes(&bytes)
            .map_err(|e| PeerError::Remote(addr.into(), format!("bad reply: {e}")))
    }

    /// Simulates a network partition: calls to `addr` fail immediately.
    pub fn block(&self, addr: &str) {
        self.blocked.write().unwrap().insert(addr.to_string());
    }

    pub fn unblock_all(&self) {
        self.blocked.write().unwrap().clear();
    }

    /// Simulates a slow network: every call waits `delay` before it is sent.
    pub fn set_delay(&self, delay: Duration) {
        *self.delay.write().unwrap() = delay;
    }

    /// Simulates a slow link to one peer: every call to `addr` waits `delay` before it is sent.
    pub fn set_delay_to(&self, addr: &str, delay: Duration) {
        self.delays_to
            .write()
            .unwrap()
            .insert(addr.to_string(), delay);
    }
}

/// The error and its causes, so a TLS failure says why (for example a certificate error).
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(next) = cur {
        out.push_str(": ");
        out.push_str(&next.to_string());
        cur = next.source();
    }
    out
}
