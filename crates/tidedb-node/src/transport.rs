//! Client side of the node-to-node API: postcard over HTTP with timeouts and pooled
//! connections. Tests can cut a node off ("partition") by blocking addresses.

use std::collections::HashSet;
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
    blocked: RwLock<HashSet<String>>,
}

impl Default for Transport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls::plain_client_config())
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(1))
            .build()
            .expect("HTTP client builds");
        Self {
            http,
            blocked: RwLock::new(HashSet::new()),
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
        let body = postcard::to_allocvec(req).expect("messages serialize");
        let send = self
            .http
            .post(format!("http://{addr}{path}"))
            .header("content-type", "application/octet-stream")
            .body(body)
            .send();
        let resp = match tokio::time::timeout(timeout, send).await {
            Err(_) => return Err(PeerError::Timeout(addr.into())),
            Ok(Err(e)) if e.is_timeout() => return Err(PeerError::Timeout(addr.into())),
            Ok(Err(e)) => return Err(PeerError::Unreachable(addr.into(), e.to_string())),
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
}
