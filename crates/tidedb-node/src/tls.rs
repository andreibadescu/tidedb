//! TLS (Transport Layer Security) for the client API and between nodes.
//!
//! In plain words: TLS wraps a TCP connection so that everything sent through it is encrypted,
//! and the server proves who it is with a *certificate*: a public key plus the names it may be
//! reached by (host names, IP addresses), signed by a *certificate authority* (CA) that the
//! client trusts. In *mutual* TLS the client presents a certificate as well, so both sides know
//! who they talk to. TideDB uses mutual TLS between nodes: only a node holding a certificate
//! signed by the cluster's CA can call another node's peer API, and a node calling a peer
//! checks that the peer's certificate names the address it dialled.
//!
//! The files are read once at startup; rotating a certificate means restarting the node.
//! TideDB uses the rustls library with the `ring` cryptography provider.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::ClientCertVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::TlsAcceptor;

use crate::config::Config;

/// Time a client has to complete the TLS handshake after connecting. Longer than any real
/// handshake, short enough that silent connections do not pile up.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The cryptography provider (ring) used by every TLS configuration of the node.
///
/// rustls marks the ring provider deprecated because ring has no post-quantum key exchange.
/// TideDB keeps it for now (see openspec/changes/archive/2026-12-15-add-tls/design.md): its
/// classic key exchange (X25519, P-256) is secure against today's attackers, and the
/// alternative provider needs a much larger C build.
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

/// The node's TLS setup, built from the files named by `--tls-cert`, `--tls-key` and `--tls-ca`.
/// Every part is `None` for an API that stays plain HTTP.
#[derive(Clone, Default)]
pub struct NodeTls {
    /// Accepts HTTPS connections on the client API (`--tls client` or `all`).
    pub client_api: Option<TlsAcceptor>,
    /// Accepts mutual-TLS connections on the peer API (`--tls peer` or `all`).
    pub peer_api: Option<TlsAcceptor>,
    /// Client side of mutual TLS, for calls to other nodes (`--tls peer` or `all`).
    pub peer_client: Option<ClientConfig>,
}

impl NodeTls {
    /// Reads and checks the files for the configured mode. The error names the flag and the file.
    pub fn load(config: &Config) -> anyhow::Result<Self> {
        let mode = config.tls;
        if !mode.client() && !mode.peer() {
            return Ok(Self::default());
        }
        let cert_path = required(&config.tls_cert, "tls-cert")?;
        let key_path = required(&config.tls_key, "tls-key")?;
        let certs = read_certs(cert_path, "--tls-cert")?;
        let key = read_key(key_path)?;
        let server =
            |verifier: Option<Arc<dyn ClientCertVerifier>>| -> anyhow::Result<TlsAcceptor> {
                let builder = ServerConfig::builder_with_provider(provider())
                    .with_safe_default_protocol_versions()
                    .context("TLS versions")?;
                let builder = match verifier {
                    Some(v) => builder.with_client_cert_verifier(v),
                    None => builder.with_no_client_auth(),
                };
                let mut server = builder
                    .with_single_cert(certs.clone(), key.clone_key())
                    .with_context(|| key_mismatch(cert_path, key_path))?;
                server.alpn_protocols = vec![b"http/1.1".to_vec()];
                Ok(TlsAcceptor::from(Arc::new(server)))
            };
        let mut tls = Self::default();
        if mode.client() {
            tls.client_api = Some(server(None)?);
        }
        if mode.peer() {
            let ca_path = required(&config.tls_ca, "tls-ca")?;
            let roots = Arc::new(read_roots(ca_path)?);
            let verifier = WebPkiClientVerifier::builder_with_provider(roots.clone(), provider())
                .build()
                .with_context(|| format!("cannot use --tls-ca {}", ca_path.display()))?;
            tls.peer_api = Some(server(Some(verifier))?);
            tls.peer_client = Some(
                ClientConfig::builder_with_provider(provider())
                    .with_safe_default_protocol_versions()
                    .context("TLS versions")?
                    .with_root_certificates(roots)
                    .with_client_auth_cert(certs.clone(), key.clone_key())
                    .with_context(|| key_mismatch(cert_path, key_path))?,
            );
        }
        Ok(tls)
    }
}

fn required<'a>(path: &'a Option<std::path::PathBuf>, flag: &str) -> anyhow::Result<&'a Path> {
    path.as_deref()
        .with_context(|| format!("--{flag} is required for this --tls mode"))
}

fn key_mismatch(cert: &Path, key: &Path) -> String {
    format!(
        "--tls-cert {} and --tls-key {} do not form a usable certificate and key",
        cert.display(),
        key.display()
    )
}

/// Reads every certificate in a PEM file; fails if the file holds none.
pub fn read_certs(path: &Path, flag: &str) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let pem =
        std::fs::read(path).with_context(|| format!("cannot read {flag} {}", path.display()))?;
    let certs = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("cannot parse {flag} {}", path.display()))?;
    anyhow::ensure!(
        !certs.is_empty(),
        "{flag} {} contains no PEM certificate",
        path.display()
    );
    Ok(certs)
}

/// True if a private key file with this mode and owner is open to more users than it should
/// be: other users must have no access at all, and the group none either, except read access to
/// a key owned by root. Kubernetes mounts Secret files that way (owner root, the pod's group,
/// mode 0440 in the Helm chart). PostgreSQL applies the same rule to its server key.
pub fn key_too_open(mode: u32, owner_uid: u32) -> bool {
    let group_read_allowed = if owner_uid == 0 { 0o040 } else { 0 };
    mode & 0o077 & !group_read_allowed != 0
}

fn read_key(path: &Path) -> anyhow::Result<PrivateKeyDer<'static>> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    let cannot_read = || format!("cannot read --tls-key {}", path.display());
    let mut file = std::fs::File::open(path).with_context(cannot_read)?;
    let meta = file.metadata().with_context(cannot_read)?;
    anyhow::ensure!(
        !key_too_open(meta.mode(), meta.uid()),
        "--tls-key {} can be read by other users (mode {:04o}); restrict it with chmod 600 \
         (a key owned by root may also be readable by its group: 640 or 440)",
        path.display(),
        meta.mode() & 0o7777
    );
    let mut pem = Vec::new();
    file.read_to_end(&mut pem).with_context(cannot_read)?;
    PrivateKeyDer::from_pem_slice(&pem).with_context(|| {
        format!(
            "--tls-key {} contains no usable PEM private key",
            path.display()
        )
    })
}

fn read_roots(path: &Path) -> anyhow::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for cert in read_certs(path, "--tls-ca")? {
        roots.add(cert).with_context(|| {
            format!(
                "--tls-ca {} holds an invalid CA certificate",
                path.display()
            )
        })?;
    }
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};

    use super::*;
    use crate::config::TlsMode;

    /// Writes `ca.crt`, `node.crt` and `node.key` (signed by the CA, named `localhost`).
    fn write_certs(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let paths = (
            dir.join("ca.crt"),
            dir.join("node.crt"),
            dir.join("node.key"),
        );
        std::fs::write(&paths.0, ca_cert.pem()).unwrap();
        std::fs::write(&paths.1, cert.pem()).unwrap();
        std::fs::write(&paths.2, key.serialize_pem()).unwrap();
        chmod(&paths.2, 0o600);
        paths
    }

    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn config(mode: TlsMode, cert: &Path, key: &Path, ca: &Path) -> Config {
        let mut c = Config::with_data_dir("/tmp/unused");
        c.tls = mode;
        c.tls_cert = Some(cert.into());
        c.tls_key = Some(key.into());
        c.tls_ca = Some(ca.into());
        c
    }

    #[test]
    fn loads_the_parts_each_mode_needs() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, cert, key) = write_certs(dir.path());
        let parts = |mode| {
            let t = NodeTls::load(&config(mode, &cert, &key, &ca)).unwrap();
            (
                t.client_api.is_some(),
                t.peer_api.is_some(),
                t.peer_client.is_some(),
            )
        };
        assert_eq!(parts(TlsMode::Off), (false, false, false));
        assert_eq!(parts(TlsMode::Client), (true, false, false));
        assert_eq!(parts(TlsMode::Peer), (false, true, true));
        assert_eq!(parts(TlsMode::All), (true, true, true));
    }

    #[test]
    fn bad_files_are_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, cert, key) = write_certs(dir.path());
        let missing = dir.path().join("missing.crt");
        let err = |c: Config| format!("{:#}", NodeTls::load(&c).err().expect("load fails"));

        let e = err(config(TlsMode::Client, &missing, &key, &ca));
        assert!(e.contains("--tls-cert") && e.contains("missing.crt"), "{e}");
        // A key file is not a certificate, and a certificate is not a key.
        let e = err(config(TlsMode::Client, &key, &key, &ca));
        assert!(e.contains("--tls-cert") && e.contains("node.key"), "{e}");
        chmod(&cert, 0o600); // so the content is checked, not the mode
        let e = err(config(TlsMode::Client, &cert, &cert, &ca));
        assert!(
            e.contains("--tls-key") && e.contains("node.crt") && e.contains("no usable PEM"),
            "{e}"
        );
        let e = err(config(TlsMode::Peer, &cert, &key, &missing));
        assert!(e.contains("--tls-ca") && e.contains("missing.crt"), "{e}");

        // A key that belongs to another certificate.
        let other = tempfile::tempdir().unwrap();
        let (_, _, other_key) = write_certs(other.path());
        let e = err(config(TlsMode::Client, &cert, &other_key, &ca));
        assert!(e.contains("--tls-cert") && e.contains("--tls-key"), "{e}");
    }

    #[test]
    fn key_permission_rule() {
        let user = 1000;
        for mode in [0o600, 0o400] {
            assert!(!key_too_open(0o100000 | mode, user), "{mode:o}");
            assert!(!key_too_open(0o100000 | mode, 0), "{mode:o}");
        }
        for mode in [0o644, 0o640, 0o604, 0o660, 0o606, 0o620, 0o610, 0o601] {
            assert!(key_too_open(0o100000 | mode, user), "{mode:o}");
        }
        // Owned by root (a Kubernetes Secret volume): the group may read, nothing more.
        for mode in [0o440, 0o640] {
            assert!(!key_too_open(0o100000 | mode, 0), "{mode:o}");
        }
        for mode in [0o644, 0o660, 0o444, 0o604, 0o650] {
            assert!(key_too_open(0o100000 | mode, 0), "{mode:o}");
        }
    }

    #[test]
    fn a_key_other_users_can_read_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, cert, key) = write_certs(dir.path());
        let load = || NodeTls::load(&config(TlsMode::Client, &cert, &key, &ca));
        for (mode, shown) in [(0o644, "0644"), (0o640, "0640"), (0o604, "0604")] {
            chmod(&key, mode);
            let e = format!("{:#}", load().err().expect("an open key is refused"));
            assert!(
                e.contains("--tls-key")
                    && e.contains("node.key")
                    && e.contains(&format!("mode {shown}"))
                    && e.contains("chmod 600"),
                "{e}"
            );
        }
        for mode in [0o600, 0o400] {
            chmod(&key, mode);
            assert!(load().is_ok(), "mode {mode:o}");
        }
    }
}
