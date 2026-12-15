//! Test certificates: a CA and node certificates signed by it, written as PEM files to a
//! temporary directory.

use std::path::{Path, PathBuf};

use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair};
use tidedb_node::Config;
use tidedb_node::config::TlsMode;

pub struct TestCa {
    issuer: Issuer<'static, KeyPair>,
    dir: tempfile::TempDir,
    /// The CA certificate (`ca.crt`).
    pub ca: PathBuf,
}

impl TestCa {
    pub fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let cert = params.self_signed(&key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.crt");
        std::fs::write(&ca, cert.pem()).unwrap();
        Self {
            issuer: Issuer::new(params, key),
            dir,
            ca,
        }
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Writes `NAME.crt` and `NAME.key`: a certificate for server and client authentication,
    /// valid for `names` (DNS names or IP addresses).
    pub fn node(&self, name: &str, names: &[&str]) -> (PathBuf, PathBuf) {
        let key = KeyPair::generate().unwrap();
        let mut params =
            CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
                .unwrap();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        let (crt, pem) = (
            self.dir.path().join(format!("{name}.crt")),
            self.dir.path().join(format!("{name}.key")),
        );
        std::fs::write(&crt, cert.pem()).unwrap();
        std::fs::write(&pem, key.serialize_pem()).unwrap();
        // Readable by its owner only, as the node requires.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pem, std::fs::Permissions::from_mode(0o600)).unwrap();
        (crt, pem)
    }

    /// Sets `mode` on `config` with a new certificate for 127.0.0.1 and localhost.
    pub fn configure(&self, config: &mut Config, mode: TlsMode, name: &str) {
        let (cert, key) = self.node(name, &["127.0.0.1", "localhost"]);
        config.tls = mode;
        config.tls_cert = Some(cert);
        config.tls_key = Some(key);
        config.tls_ca = Some(self.ca.clone());
    }
}
