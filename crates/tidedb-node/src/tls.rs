//! TLS (Transport Layer Security) for the client API and between nodes.
//!
//! In plain words: TLS wraps a TCP connection so that everything sent through it is encrypted,
//! and the server proves who it is with a *certificate*: a public key plus the names it may be
//! reached by (host names, IP addresses), signed by a *certificate authority* (CA) that the
//! client trusts. TideDB uses the rustls library with the `ring` cryptography provider.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::{ClientConfig, RootCertStore};

/// The cryptography provider (ring) used by every TLS configuration of the node.
///
/// rustls marks the ring provider deprecated because ring has no post-quantum key exchange.
/// TideDB keeps it for now (see openspec/changes/add-tls/design.md): its classic key exchange
/// (X25519, P-256) is secure against today's attackers, and the alternative provider needs a
/// much larger C build.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Installs ring as the process-wide default provider, for HTTP clients that pick the default
/// themselves. Does nothing if a default is already installed.
pub fn install_crypto_provider() {
    let _ = Arc::unwrap_or_clone(provider()).install_default();
}

/// A client configuration that trusts no certificate, for HTTP clients that only speak plain
/// HTTP. It keeps the client from loading the system's certificates, which a minimal container
/// image does not have.
pub fn plain_client_config() -> ClientConfig {
    ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(RootCertStore::empty())
        .with_no_client_auth()
}
