//! Client authentication: bearer tokens with a role each.
//!
//! In plain words: a *token* is a long random secret that a client sends with every request,
//! in the header `Authorization: Bearer <token>`. The node checks it against a *token file*
//! (`--auth-tokens`) that lists, for each token, a name (shown in logs), a role (what the token
//! may do) and the token's SHA-256 hash. The node never stores the tokens themselves, so a copy
//! of the file does not let anyone in. Tokens are long random values, so a fast hash is enough:
//! nobody can work back from the hash to the token (passwords, which people choose, need slow
//! hashes instead).
//!
//! Roles are ordered, each allowing everything the previous one allows:
//!
//! | Role      | Allows                                          |
//! |-----------|-------------------------------------------------|
//! | `monitor` | `GET /metrics`, `GET /v1/cluster`               |
//! | `read`    | plus `GET /v1/kv/{key}` and `GET /v1/scan`      |
//! | `write`   | plus `PUT` and `DELETE /v1/kv/{key}`            |
//! | `admin`   | plus `POST /v1/admin/...`                       |
//!
//! The health probes stay open. The node re-reads the token file when it changes, so tokens can
//! be added and revoked without a restart; a broken file is ignored and the previous tokens stay
//! in effect.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio_util::sync::CancellationToken;

use crate::metrics::Metrics;

/// How often the node checks the token file for changes.
pub const RELOAD_INTERVAL: Duration = Duration::from_secs(2);

/// What a token may do. Each role allows everything the roles before it allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Monitor,
    Read,
    Write,
    Admin,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Monitor, Role::Read, Role::Write, Role::Admin];

    pub fn name(self) -> &'static str {
        match self {
            Role::Monitor => "monitor",
            Role::Read => "read",
            Role::Write => "write",
            Role::Admin => "admin",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Role::ALL
            .into_iter()
            .find(|r| r.name() == s)
            .ok_or_else(|| format!("unknown role '{s}' (expected monitor, read, write or admin)"))
    }
}

/// The role a request needs, from its method and the route it matched (`/v1/kv/{key}`), or
/// `None` for the open health probes (`GET` and `HEAD` only). Requests that matched no route,
/// and other methods on the health paths, need a token of any role. A route not listed here
/// needs `admin`, so a new endpoint is never open by mistake.
pub fn required_role(method: &Method, route: Option<&str>) -> Option<Role> {
    let Some(route) = route else {
        return Some(Role::Monitor);
    };
    let read = method == Method::GET || method == Method::HEAD;
    match route {
        "/health/live" | "/health/ready" if read => None,
        "/health/live" | "/health/ready" => Some(Role::Monitor),
        "/metrics" | "/v1/cluster" => Some(Role::Monitor),
        "/v1/kv/{key}" if read => Some(Role::Read),
        // Only GET is routed; other methods get 405 after this check.
        "/v1/scan" => Some(Role::Read),
        "/v1/kv/{key}" => Some(Role::Write),
        _ => Some(Role::Admin),
    }
}

/// The SHA-256 of a token, as stored in the token file.
pub fn hash(token: &str) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    digest.as_ref().try_into().expect("SHA-256 is 32 bytes")
}

/// `sha256:` and the hash in lowercase hex: the third field of a token file line.
pub fn hash_field(token: &str) -> String {
    let hex: String = hash(token).iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// True if `name` can be a token name: 1 to 64 letters, digits, `.`, `_` or `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub name: String,
    pub role: Role,
}

/// The tokens of one version of the token file, by hash.
#[derive(Debug, Default)]
pub struct Tokens {
    by_hash: HashMap<[u8; 32], Token>,
}

impl Tokens {
    /// Parses a token file: `NAME ROLE sha256:HEX` per line, blank lines and `#` comments
    /// ignored. The error starts with `line N:` for a bad line.
    pub fn parse(content: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(content).map_err(|_| "is not UTF-8 text".to_string())?;
        let mut by_hash = HashMap::new();
        let mut names: HashMap<String, usize> = HashMap::new();
        let mut lines_of: HashMap<[u8; 32], usize> = HashMap::new();
        for (i, line) in text.lines().enumerate() {
            let n = i + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [name, role, hash] = fields[..] else {
                return Err(format!(
                    "line {n}: expected NAME ROLE sha256:HEX, found {} fields",
                    fields.len()
                ));
            };
            if !valid_name(name) {
                return Err(format!(
                    "line {n}: invalid name '{name}' (1 to 64 letters, digits, '.', '_' or '-')"
                ));
            }
            let role: Role = role.parse().map_err(|e| format!("line {n}: {e}"))?;
            let hash = parse_hash(hash).ok_or_else(|| {
                format!("line {n}: expected sha256: and 64 lowercase hex digits, found '{hash}'")
            })?;
            if let Some(first) = names.insert(name.to_string(), n) {
                return Err(format!(
                    "line {n}: the name '{name}' is already used on line {first}"
                ));
            }
            if let Some(first) = lines_of.insert(hash, n) {
                return Err(format!(
                    "line {n}: the same token hash is already listed on line {first}"
                ));
            }
            by_hash.insert(
                hash,
                Token {
                    name: name.to_string(),
                    role,
                },
            );
        }
        if by_hash.is_empty() {
            return Err("contains no tokens".into());
        }
        Ok(Self { by_hash })
    }

    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }

    /// The token with this hash. Looking the hash up (instead of comparing tokens byte by byte)
    /// means timing cannot tell an attacker how close a guess was.
    pub fn find(&self, token: &str) -> Option<&Token> {
        self.by_hash.get(&hash(token))
    }
}

fn parse_hash(field: &str) -> Option<[u8; 32]> {
    let hex = field.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// A token file read and checked at startup.
pub struct TokenFile {
    pub path: PathBuf,
    pub tokens: Tokens,
    content: Vec<u8>,
}

/// Refuses a token file that a user other than its owner may change (group or other users'
/// write bit): whoever can write it can give themselves an admin token. Reading it is harmless:
/// it holds only hashes. Kubernetes mounts Secrets read-only (the chart uses 0440).
fn check_mode(path: &Path, mode: u32) -> Result<(), String> {
    if mode & 0o022 != 0 {
        return Err(format!(
            "--auth-tokens {} can be changed by other users (mode {:04o}); restrict it with chmod \
             644 or stricter",
            path.display(),
            mode & 0o7777
        ));
    }
    Ok(())
}

/// Reads the token file through one open file, checking the permissions of that same file (so
/// the file cannot be swapped between the check and the read).
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let cannot = |e: std::io::Error| format!("cannot read --auth-tokens {}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(cannot)?;
    check_mode(path, file.metadata().map_err(cannot)?.mode())?;
    let mut content = Vec::new();
    file.read_to_end(&mut content).map_err(cannot)?;
    Ok(content)
}

impl TokenFile {
    /// Reads and parses the file named by `--auth-tokens`. The error names the file and line.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let content = read_file(path).map_err(anyhow::Error::msg)?;
        let tokens = Tokens::parse(&content)
            .map_err(|e| anyhow::anyhow!("--auth-tokens {} {e}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            tokens,
            content,
        })
    }
}

/// Why a request was refused; the `reason` label of `tidedb_auth_failures_total`.
#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    /// No `Authorization: Bearer` header.
    Missing,
    /// A token that is not in the token file.
    Invalid,
    /// A known token whose role does not allow the request.
    Forbidden { token: Token, needed: Role },
}

impl Denied {
    pub fn reason(&self) -> &'static str {
        match self {
            Denied::Missing => "missing",
            Denied::Invalid => "invalid",
            Denied::Forbidden { .. } => "forbidden",
        }
    }
}

struct Current {
    tokens: Arc<Tokens>,
    /// The file content last read, or `None` after a read error (so the same content is parsed
    /// again when the file comes back).
    content: Option<Vec<u8>>,
    /// The error that made the latest content unusable, logged once.
    error: Option<String>,
}

/// The node's authentication: the current tokens and the file they come from.
pub struct Auth {
    path: PathBuf,
    state: RwLock<Current>,
    metrics: Arc<Metrics>,
}

impl Auth {
    pub fn new(file: TokenFile, metrics: Arc<Metrics>) -> Self {
        for reason in ["missing", "invalid", "forbidden"] {
            metrics.auth_failures.touch(&[reason]);
        }
        Self {
            path: file.path,
            state: RwLock::new(Current {
                tokens: Arc::new(file.tokens),
                content: Some(file.content),
                error: None,
            }),
            metrics,
        }
    }

    /// Checks the `Authorization` header against the tokens for a request that needs `needed`.
    /// Refusals are counted.
    pub fn check(&self, header: Option<&HeaderValue>, needed: Role) -> Result<Token, Denied> {
        let result = self.decide(header, needed);
        if let Err(denied) = &result {
            self.metrics.auth_failures.inc(&[denied.reason()]);
        }
        result
    }

    fn decide(&self, header: Option<&HeaderValue>, needed: Role) -> Result<Token, Denied> {
        let token = header.and_then(bearer).ok_or(Denied::Missing)?;
        let tokens = self.state.read().unwrap().tokens.clone();
        let found = tokens.find(token).ok_or(Denied::Invalid)?;
        if found.role < needed {
            return Err(Denied::Forbidden {
                token: found.clone(),
                needed,
            });
        }
        Ok(found.clone())
    }

    /// True while the latest content of the token file is the one in use.
    pub fn file_valid(&self) -> bool {
        self.state.read().unwrap().error.is_none()
    }

    /// Reads the token file and, if it changed, uses the new tokens; a file that cannot be read
    /// or parsed is logged once and the previous tokens stay in effect.
    pub async fn reload(&self) {
        let path = self.path.clone();
        let read = tokio::task::spawn_blocking(move || read_file(&path))
            .await
            .unwrap_or_else(|e| Err(format!("reading the token file failed: {e}")));
        let mut state = self.state.write().unwrap();
        let problem = match read {
            Ok(content) if state.content.as_ref() == Some(&content) => return,
            Ok(content) => {
                let parsed = Tokens::parse(&content);
                state.content = Some(content);
                match parsed {
                    Ok(tokens) => {
                        tracing::info!(
                            file = %self.path.display(),
                            tokens = tokens.len(),
                            "token file reloaded"
                        );
                        state.tokens = Arc::new(tokens);
                        state.error = None;
                        return;
                    }
                    Err(e) => format!("--auth-tokens {} {e}", self.path.display()),
                }
            }
            Err(problem) => {
                state.content = None;
                problem
            }
        };
        if state.error.as_ref() != Some(&problem) {
            tracing::error!(
                error = %problem,
                "the changed token file cannot be used; the previous tokens stay in effect"
            );
            state.error = Some(problem);
        }
    }

    /// Checks the token file every [`RELOAD_INTERVAL`] until `stop` is cancelled.
    pub async fn watch(self: Arc<Self>, stop: CancellationToken) {
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(RELOAD_INTERVAL) => self.reload().await,
            }
        }
    }
}

/// The token in an `Authorization: Bearer <token>` header (the scheme is case-insensitive).
fn bearer(value: &HeaderValue) -> Option<&str> {
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Middleware for the client API: lets a request through only with a token whose role allows
/// it. Runs before the handler, so a refused request never touches data.
pub async fn require(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    let route = req.extensions().get::<MatchedPath>().map(|p| p.as_str());
    let Some(needed) = required_role(req.method(), route) else {
        return next.run(req).await;
    };
    match auth.check(req.headers().get(header::AUTHORIZATION), needed) {
        Ok(token) => {
            if needed == Role::Admin {
                tracing::info!(token = %token.name, method = %req.method(), path = req.uri().path(), "admin request");
            }
            next.run(req).await
        }
        Err(denied) => refuse(denied, req.method(), req.uri().path()),
    }
}

fn refuse(denied: Denied, method: &Method, path: &str) -> Response {
    match denied {
        Denied::Forbidden { token, needed } => {
            tracing::info!(token = %token.name, role = %token.role, needed = %needed, %method, path, "request refused: role too low");
            crate::api::error_response(
                StatusCode::FORBIDDEN,
                "forbidden",
                format!(
                    "token '{}' has the role {}; {method} {path} needs {needed}",
                    token.name, token.role
                ),
            )
        }
        Denied::Missing | Denied::Invalid => {
            let message = if denied == Denied::Missing {
                "missing bearer token: send the header Authorization: Bearer <token>"
            } else {
                "invalid token"
            };
            tracing::debug!(reason = denied.reason(), %method, path, "request refused: not authenticated");
            let mut response = crate::api::error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                message.into(),
            );
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"tidedb\""),
            );
            response.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(name: &str, role: &str, token: &str) -> String {
        format!("{name} {role} {}\n", hash_field(token))
    }

    #[test]
    fn hash_field_is_sha256_hex() {
        // `printf %s abc | sha256sum`
        assert_eq!(
            hash_field("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_names_roles_and_hashes() {
        // Fields may be separated by several spaces or tabs; lines may be indented, and a
        // Windows line ending is fine.
        let file = format!(
            "# comment\n\n{}  prom \t monitor  {}\r\n{}",
            line("app", "write", "t-app"),
            hash_field("t-prom"),
            line("ops.1_x-y", "admin", "t-ops")
        );
        let tokens = Tokens::parse(file.as_bytes()).unwrap();
        assert_eq!(tokens.len(), 3);
        let app = tokens.find("t-app").unwrap();
        assert_eq!((app.name.as_str(), app.role), ("app", Role::Write));
        assert_eq!(tokens.find("t-prom").unwrap().role, Role::Monitor);
        assert_eq!(tokens.find("t-ops").unwrap().name, "ops.1_x-y");
        assert!(tokens.find("t-other").is_none());
        assert!(tokens.find("T-APP").is_none());
    }

    #[test]
    fn bad_lines_are_named_by_number() {
        let ok = line("a", "read", "ta");
        let cases = [
            (
                format!("{ok}# x\nb owner {}", hash_field("tb")),
                "line 3: unknown role 'owner'",
            ),
            (
                format!("{ok}b read"),
                "line 2: expected NAME ROLE sha256:HEX, found 2 fields",
            ),
            (
                format!("{ok}b/c read {}", hash_field("tb")),
                "line 2: invalid name 'b/c'",
            ),
            (
                format!("{ok}b read sha256:abc"),
                "line 2: expected sha256: and 64",
            ),
            (
                format!("{ok}b read {}", hash_field("tb").to_uppercase()),
                "line 2: expected sha256:",
            ),
            (
                format!("{ok}{}", line("a", "write", "tb")),
                "line 2: the name 'a' is already used on line 1",
            ),
            (
                format!("{ok}{}", line("b", "write", "ta")),
                "line 2: the same token hash is already listed on line 1",
            ),
            ("# only a comment\n\n".to_string(), "contains no tokens"),
        ];
        for (file, want) in cases {
            let err = Tokens::parse(file.as_bytes()).unwrap_err();
            assert!(err.starts_with(want), "{file:?}: {err}");
        }
        assert_eq!(Tokens::parse(b"\xff\xfe").unwrap_err(), "is not UTF-8 text");
        let long = "n".repeat(65);
        assert!(Tokens::parse(line(&long, "read", "t").as_bytes()).is_err());
        assert!(Tokens::parse(line(&long[..64], "read", "t").as_bytes()).is_ok());
    }

    #[test]
    fn each_route_needs_its_role() {
        let need = |m: Method, r: &str| required_role(&m, Some(r));
        assert_eq!(need(Method::GET, "/health/live"), None);
        assert_eq!(need(Method::GET, "/health/ready"), None);
        assert_eq!(need(Method::HEAD, "/health/ready"), None);
        // Other methods on the probe paths are not probes: any token, then 405.
        assert_eq!(need(Method::POST, "/health/live"), Some(Role::Monitor));
        assert_eq!(need(Method::DELETE, "/health/ready"), Some(Role::Monitor));
        assert_eq!(need(Method::GET, "/metrics"), Some(Role::Monitor));
        assert_eq!(need(Method::GET, "/v1/cluster"), Some(Role::Monitor));
        assert_eq!(need(Method::GET, "/v1/kv/{key}"), Some(Role::Read));
        assert_eq!(need(Method::HEAD, "/v1/kv/{key}"), Some(Role::Read));
        assert_eq!(need(Method::PUT, "/v1/kv/{key}"), Some(Role::Write));
        assert_eq!(need(Method::DELETE, "/v1/kv/{key}"), Some(Role::Write));
        assert_eq!(need(Method::POST, "/v1/kv/{key}"), Some(Role::Write));
        assert_eq!(need(Method::GET, "/v1/scan"), Some(Role::Read));
        assert_eq!(need(Method::POST, "/v1/scan"), Some(Role::Read));
        assert_eq!(need(Method::POST, "/v1/admin/repair"), Some(Role::Admin));
        assert_eq!(
            need(Method::POST, "/v1/admin/remove/{node_id}"),
            Some(Role::Admin)
        );
        // A route this table does not know needs the highest role; no route at all needs a token.
        assert_eq!(need(Method::GET, "/v2/new"), Some(Role::Admin));
        assert_eq!(required_role(&Method::GET, None), Some(Role::Monitor));
        assert!(
            Role::Monitor < Role::Read && Role::Read < Role::Write && Role::Write < Role::Admin
        );
    }

    #[test]
    fn bearer_header_parsing() {
        let h = |s: &str| HeaderValue::from_str(s).unwrap();
        assert_eq!(bearer(&h("Bearer abc")), Some("abc"));
        assert_eq!(bearer(&h("bearer  abc ")), Some("abc"));
        assert_eq!(bearer(&h("Basic abc")), None);
        assert_eq!(bearer(&h("Bearer")), None);
        assert_eq!(bearer(&h("Bearer   ")), None);
    }

    fn auth_with(file: &str) -> (Auth, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens");
        std::fs::write(&path, file).unwrap();
        let auth = Auth::new(TokenFile::load(&path).unwrap(), Arc::new(Metrics::new()));
        (auth, dir)
    }

    #[test]
    fn check_decides_and_counts() {
        let (auth, _dir) = auth_with(&(line("r", "read", "tr") + &line("w", "write", "tw")));
        let h = |s: &str| HeaderValue::from_str(&format!("Bearer {s}")).unwrap();
        assert_eq!(auth.check(None, Role::Read), Err(Denied::Missing));
        assert_eq!(
            auth.check(Some(&h("nope")), Role::Read),
            Err(Denied::Invalid)
        );
        assert_eq!(auth.check(Some(&h("tr")), Role::Read).unwrap().name, "r");
        assert!(matches!(
            auth.check(Some(&h("tr")), Role::Write),
            Err(Denied::Forbidden {
                needed: Role::Write,
                ..
            })
        ));
        assert_eq!(auth.check(Some(&h("tw")), Role::Monitor).unwrap().name, "w");
        let m = &auth.metrics.auth_failures;
        assert_eq!(
            (
                m.get(&["missing"]),
                m.get(&["invalid"]),
                m.get(&["forbidden"])
            ),
            (1, 1, 1)
        );
    }

    #[tokio::test]
    async fn reload_uses_valid_changes_and_ignores_broken_ones() {
        let (auth, dir) = auth_with(&line("a", "read", "ta"));
        let path = dir.path().join("tokens");
        let h = |s: &str| HeaderValue::from_str(&format!("Bearer {s}")).unwrap();

        std::fs::write(&path, line("b", "read", "tb")).unwrap();
        auth.reload().await;
        assert_eq!(auth.check(Some(&h("ta")), Role::Read), Err(Denied::Invalid));
        assert!(auth.check(Some(&h("tb")), Role::Read).is_ok());
        assert!(auth.file_valid());

        std::fs::write(&path, "b superuser x\n").unwrap();
        auth.reload().await;
        assert!(
            auth.check(Some(&h("tb")), Role::Read).is_ok(),
            "previous tokens stay"
        );
        assert!(!auth.file_valid());

        std::fs::remove_file(&path).unwrap();
        auth.reload().await;
        assert!(auth.check(Some(&h("tb")), Role::Read).is_ok());
        assert!(!auth.file_valid());

        // The same content as the tokens in use comes back: valid again.
        std::fs::write(&path, line("b", "read", "tb")).unwrap();
        auth.reload().await;
        assert!(auth.file_valid());
        assert!(auth.check(Some(&h("tb")), Role::Read).is_ok());

        // A file others may change is not used, even with the same content, until it is fixed.
        for mode in [0o666, 0o664] {
            chmod(&path, mode);
            auth.reload().await;
            assert!(!auth.file_valid(), "mode {mode:o}");
            chmod(&path, 0o644);
            auth.reload().await;
            assert!(auth.file_valid());
        }
    }

    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_token_file_others_may_change_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("open-tokens");
        std::fs::write(&path, line("a", "admin", "ta")).unwrap();
        for mode in [0o666, 0o602, 0o664, 0o620] {
            chmod(&path, mode);
            let e = TokenFile::load(&path).err().unwrap().to_string();
            assert!(
                e.contains("--auth-tokens")
                    && e.contains("open-tokens")
                    && e.contains(&format!("mode {mode:04o}")),
                "{e}"
            );
        }
        // Readable by everyone is fine: the file holds only hashes.
        for mode in [0o644, 0o640, 0o440, 0o600, 0o400] {
            chmod(&path, mode);
            assert!(TokenFile::load(&path).is_ok(), "mode {mode:o}");
        }
    }

    #[test]
    fn load_errors_name_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-tokens");
        let e = TokenFile::load(&missing).err().unwrap().to_string();
        assert!(
            e.contains("--auth-tokens") && e.contains("missing-tokens"),
            "{e}"
        );
        let bad = dir.path().join("bad-tokens");
        std::fs::write(&bad, "x read nothex\n").unwrap();
        let e = TokenFile::load(&bad).err().unwrap().to_string();
        assert!(e.contains("bad-tokens") && e.contains("line 1"), "{e}");
    }
}
