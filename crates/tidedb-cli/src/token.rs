//! `tidedb token`: creates tokens for nodes started with `--auth-tokens`.
//!
//! In plain words: a token is a long random secret that the CLI or an application sends with
//! every request. The node's token file holds, for each token, a name, a role and the token's
//! SHA-256 hash, never the token itself. `tidedb token create` writes the token to a file only
//! its owner can read and prints the line to add to the token file.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use ring::rand::SecureRandom;

#[derive(Subcommand)]
pub enum TokenCommand {
    /// Write a new random token to a file (mode 0600) and print its line for the token file.
    Create(CreateArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Role {
    /// Metrics and cluster status.
    Monitor,
    /// Plus reading keys.
    Read,
    /// Plus writing and deleting keys.
    Write,
    /// Everything, including repair, cleanup, decommission and remove.
    Admin,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Monitor => "monitor",
            Role::Read => "read",
            Role::Write => "write",
            Role::Admin => "admin",
        }
    }
}

#[derive(Args)]
pub struct CreateArgs {
    /// Name of the token, shown in the node's logs: 1 to 64 letters, digits, '.', '_' or '-'.
    #[arg(long)]
    name: String,
    /// What the token may do.
    #[arg(long, value_enum)]
    role: Role,
    /// File to write the token to (never overwritten).
    #[arg(long)]
    out: PathBuf,
}

pub fn run(cmd: TokenCommand) -> anyhow::Result<()> {
    match cmd {
        TokenCommand::Create(a) => create(&a),
    }
}

fn create(a: &CreateArgs) -> anyhow::Result<()> {
    let valid = (1..=64).contains(&a.name.len())
        && a.name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        bail!("--name must be 1 to 64 letters, digits, '.', '_' or '-'");
    }
    if a.out.exists() {
        bail!(
            "{} already exists; refusing to overwrite it",
            a.out.display()
        );
    }
    let token = new_token()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&a.out)
        .with_context(|| format!("cannot create {}", a.out.display()))?;
    file.write_all(format!("{token}\n").as_bytes())
        .with_context(|| format!("cannot write {}", a.out.display()))?;
    println!("{} {} {}", a.name, a.role.name(), hash_field(&token));
    eprintln!(
        "wrote the token to {}; add the line above to the node's token file (--auth-tokens)",
        a.out.display()
    );
    Ok(())
}

/// `tdb_` and 64 hex digits: 32 bytes (256 bits) from the operating system's random generator.
fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("the system's random number generator failed"))?;
    Ok(format!("tdb_{}", hex(&bytes)))
}

/// `sha256:` and the token's SHA-256 in lowercase hex, as the token file expects.
pub fn hash_field(token: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    format!("sha256:{}", hex(digest.as_ref()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_hashed_like_sha256sum() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_ne!(a, b);
        assert!(a.starts_with("tdb_") && a.len() == 68, "{a}");
        // `printf %s abc | sha256sum`
        assert_eq!(
            hash_field("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
