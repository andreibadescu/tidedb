//! The operator's client for the TideDB client API: the member list and decommissioning.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, anyhow};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use tidedb_types::api::{ClusterStatus, ErrorResponse, OperationResponse};

use crate::reconcile::Nodes;

/// How long a member-list request may take.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a decommission may take: the node hands all its data over before it answers.
pub const DECOMMISSION_TIMEOUT: Duration = Duration::from_secs(600);

/// Talks to the nodes over HTTP or HTTPS, with the cluster's CA certificate and an admin token
/// that is read from its file again for every request (a rotated token works without a
/// restart).
pub struct HttpNodes {
    http: reqwest::Client,
    /// The client Service, such as `https://tidedb.db.svc:7070`.
    base: String,
    scheme: &'static str,
    token_file: Option<PathBuf>,
}

impl HttpNodes {
    /// `node` is the client Service URL (`http://` is assumed without a scheme); `ca_cert` the
    /// CA certificate to trust for HTTPS (instead of the system's); `token_file` the file with
    /// the token to send.
    pub fn new(
        node: &str,
        ca_cert: Option<&Path>,
        token_file: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let node = node.trim_end_matches('/');
        let (scheme, base) = if let Some(rest) = node.strip_prefix("https://") {
            ("https", format!("https://{rest}"))
        } else if let Some(rest) = node.strip_prefix("http://") {
            ("http", format!("http://{rest}"))
        } else {
            ("http", format!("http://{node}"))
        };
        // reqwest is built without a default TLS provider; use ring, like the nodes.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(5));
        if scheme == "http" {
            let plain = rustls::ClientConfig::builder()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
            builder = builder.tls_backend_preconfigured(plain);
        } else if let Some(path) = ca_cert {
            let pem = std::fs::read(path)
                .with_context(|| format!("cannot read --ca-cert {}", path.display()))?;
            let certs = reqwest::Certificate::from_pem_bundle(&pem)
                .with_context(|| format!("cannot parse --ca-cert {}", path.display()))?;
            anyhow::ensure!(
                !certs.is_empty(),
                "--ca-cert {} contains no PEM certificate",
                path.display()
            );
            builder = builder.tls_certs_only(certs);
        }
        let http = builder.build().map_err(|e| {
            anyhow!("cannot set up the HTTP client: {e}; for https:// nodes, give --ca-cert")
        })?;
        Ok(Self {
            http,
            base,
            scheme,
            token_file,
        })
    }

    fn authorize(&self, req: reqwest::RequestBuilder) -> anyhow::Result<reqwest::RequestBuilder> {
        let Some(path) = &self.token_file else {
            return Ok(req);
        };
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read --token-file {}", path.display()))?;
        let token = text.trim();
        anyhow::ensure!(
            !token.is_empty(),
            "--token-file {} is empty",
            path.display()
        );
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("the token contains characters that cannot be sent in a header")?;
        value.set_sensitive(true);
        Ok(req.header(AUTHORIZATION, value))
    }
}

/// The error a node answered with, as `code (status): message`.
async fn failure(what: &str, resp: reqwest::Response) -> anyhow::Error {
    let status = resp.status().as_u16();
    let body = resp.bytes().await.unwrap_or_default();
    match serde_json::from_slice::<ErrorResponse>(&body) {
        Ok(e) => anyhow!("{what}: {} ({status}): {}", e.error.code, e.error.message),
        Err(_) => anyhow!("{what}: HTTP {status}: {}", String::from_utf8_lossy(&body)),
    }
}

/// An error and its causes, joined (reqwest hides the reason, such as a certificate error, in
/// the causes).
fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(next) = cur {
        out.push_str(": ");
        out.push_str(&next.to_string());
        cur = next.source();
    }
    out
}

impl Nodes for HttpNodes {
    async fn members(&self) -> anyhow::Result<ClusterStatus> {
        let url = format!("{}/v1/cluster", self.base);
        let resp = self
            .authorize(self.http.get(&url).timeout(STATUS_TIMEOUT))?
            .send()
            .await
            .map_err(|e| anyhow!("GET {url}: {}", chain(&e)))?;
        if !resp.status().is_success() {
            return Err(failure(&format!("GET {url}"), resp).await);
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| anyhow!("GET {url}: {}", chain(&e)))?;
        serde_json::from_slice(&body).map_err(|e| anyhow!("GET {url}: unexpected answer: {e}"))
    }

    async fn decommission(&self, address: &str) -> anyhow::Result<String> {
        let url = format!("{}://{address}/v1/admin/decommission", self.scheme);
        let resp = self
            .authorize(self.http.post(&url).timeout(DECOMMISSION_TIMEOUT))?
            .send()
            .await
            .map_err(|e| anyhow!("POST {url}: {}", chain(&e)))?;
        if !resp.status().is_success() {
            return Err(failure(&format!("POST {url}"), resp).await);
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| anyhow!("POST {url}: {}", chain(&e)))?;
        let result: OperationResponse = serde_json::from_slice(&body)
            .map_err(|e| anyhow!("POST {url}: unexpected answer: {e}"))?;
        Ok(result.detail.unwrap_or(result.status))
    }
}
