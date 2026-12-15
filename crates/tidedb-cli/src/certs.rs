//! `tidedb certs`: creates a certificate authority (CA) and node certificates for TLS.
//!
//! In plain words: a *certificate* binds a public key to names (host names, IP addresses), and
//! a *CA* is a key whose signature makes a certificate trusted. Every node gets a certificate
//! signed by the cluster's CA; nodes and clients trust the CA, so they trust every node, and a
//! node only accepts peers whose certificate the CA signed. Keys are ECDSA P-256.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};

#[derive(Subcommand)]
pub enum CertsCommand {
    /// Create a CA: DIR/ca.crt (give it to nodes and clients) and DIR/ca.key (keep it secret).
    Ca(CaArgs),
    /// Create DIR/NAME.crt and DIR/NAME.key for a node, signed by the CA, valid for server and
    /// client authentication.
    Node(NodeArgs),
}

#[derive(Args)]
pub struct CaArgs {
    /// Directory to write ca.crt and ca.key to (created if missing).
    #[arg(long)]
    out: PathBuf,
    /// Days the CA certificate stays valid.
    #[arg(long, default_value_t = 3650)]
    days: u64,
}

#[derive(Args)]
pub struct NodeArgs {
    /// Directory with ca.crt and ca.key from `tidedb certs ca`.
    #[arg(long)]
    ca: PathBuf,
    /// Directory to write NAME.crt and NAME.key to (created if missing).
    #[arg(long)]
    out: PathBuf,
    /// File name and common name of the certificate, e.g. node-1.
    #[arg(long)]
    name: String,
    /// A DNS name or IP address the node is reached by (repeat for each). localhost and
    /// 127.0.0.1 are always added.
    #[arg(long = "host", required = true)]
    hosts: Vec<String>,
    /// Days the certificate stays valid.
    #[arg(long, default_value_t = 825)]
    days: u64,
}

pub fn run(cmd: CertsCommand) -> anyhow::Result<()> {
    match cmd {
        CertsCommand::Ca(a) => create_ca(&a),
        CertsCommand::Node(a) => create_node(&a),
    }
}

fn create_ca(a: &CaArgs) -> anyhow::Result<()> {
    let (crt, key) = (a.out.join("ca.crt"), a.out.join("ca.key"));
    refuse_existing(&[&crt, &key])?;
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = name("TideDB CA");
    // The CA signs node certificates only, never other CAs.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    validity(&mut params, a.days)?;
    let signing_key = KeyPair::generate()?;
    let cert = params.self_signed(&signing_key)?;
    write_new(&a.out, &key, &signing_key.serialize_pem(), true)?;
    write_new(&a.out, &crt, &cert.pem(), false)?;
    println!("wrote {} and {}", crt.display(), key.display());
    Ok(())
}

fn create_node(a: &NodeArgs) -> anyhow::Result<()> {
    if a.name.is_empty() || a.name.contains(['/', '\\']) || a.name.starts_with('.') {
        bail!("--name must be a plain file name, e.g. node-1");
    }
    let (crt, key) = (
        a.out.join(format!("{}.crt", a.name)),
        a.out.join(format!("{}.key", a.name)),
    );
    refuse_existing(&[&crt, &key])?;
    let (ca_crt, ca_key) = (a.ca.join("ca.crt"), a.ca.join("ca.key"));
    let ca_crt_pem = std::fs::read_to_string(&ca_crt)
        .with_context(|| format!("cannot read {}", ca_crt.display()))?;
    let ca_key_pem = std::fs::read_to_string(&ca_key)
        .with_context(|| format!("cannot read {}", ca_key.display()))?;
    let ca_signing_key = KeyPair::from_pem(&ca_key_pem)
        .with_context(|| format!("{} is not a PEM private key", ca_key.display()))?;
    let issuer = Issuer::from_ca_cert_pem(&ca_crt_pem, ca_signing_key)
        .with_context(|| format!("{} is not a PEM CA certificate", ca_crt.display()))?;

    let mut names: Vec<String> = Vec::new();
    for host in a
        .hosts
        .iter()
        .map(String::as_str)
        .chain(["localhost", "127.0.0.1"])
    {
        if !names.iter().any(|n| n == host) {
            names.push(host.to_string());
        }
    }
    let mut params = CertificateParams::new(names.clone())
        .with_context(|| format!("invalid --host in {names:?}"))?;
    params.distinguished_name = name(&a.name);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    params.use_authority_key_identifier_extension = true;
    validity(&mut params, a.days)?;
    let signing_key = KeyPair::generate()?;
    let cert = params.signed_by(&signing_key, &issuer)?;
    write_new(&a.out, &key, &signing_key.serialize_pem(), true)?;
    write_new(&a.out, &crt, &cert.pem(), false)?;
    println!(
        "wrote {} and {} for {}",
        crt.display(),
        key.display(),
        names.join(", ")
    );
    Ok(())
}

fn name(common_name: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, common_name);
    dn
}

/// Valid from an hour ago (tolerates clocks a little behind) for `days` days.
fn validity(params: &mut CertificateParams, days: u64) -> anyhow::Result<()> {
    anyhow::ensure!(
        (1..=36_500).contains(&days),
        "--days must be between 1 and 36500"
    );
    let now = SystemTime::now();
    params.not_before = (now - Duration::from_secs(3600)).into();
    params.not_after = (now + Duration::from_secs(days * 24 * 3600)).into();
    Ok(())
}

fn refuse_existing(paths: &[&Path]) -> anyhow::Result<()> {
    for p in paths {
        if p.exists() {
            bail!("{} already exists; refusing to overwrite it", p.display());
        }
    }
    Ok(())
}

/// Writes a new file (never replacing one); private keys get mode 0600.
fn write_new(dir: &Path, path: &Path, contents: &str, private: bool) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if private { 0o600 } else { 0o644 })
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))
}
