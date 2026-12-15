//! A small client for S3-compatible object storage: `PUT` and `GET` of objects, signed with
//! AWS Signature Version 4.
//!
//! In plain words: every request carries an `Authorization` header that proves the sender
//! knows the secret key without sending it. The signer writes the request in a fixed
//! ("canonical") form, hashes it, and computes an HMAC-SHA256 of that hash with a key derived
//! from the secret, the date, the region and the service. The server repeats the calculation and
//! compares. URLs are path-style (`ENDPOINT/BUCKET/KEY`), which AWS and other S3-compatible
//! servers accept.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use ring::{digest, hmac};

/// Largest object one `PUT` may upload.
pub const MAX_PUT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// `x-amz-content-sha256` for a body that is streamed and not hashed up front.
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// Access key, secret and optional session token. Never printed.
#[derive(Clone)]
pub struct Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

impl Credentials {
    /// Reads `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`.
    pub fn from_env() -> anyhow::Result<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let access_key = var("AWS_ACCESS_KEY_ID")
            .ok_or_else(|| anyhow!("set AWS_ACCESS_KEY_ID to use object storage"))?;
        let secret_key = var("AWS_SECRET_ACCESS_KEY")
            .ok_or_else(|| anyhow!("set AWS_SECRET_ACCESS_KEY to use object storage"))?;
        Ok(Self {
            access_key,
            secret_key,
            session_token: var("AWS_SESSION_TOKEN"),
        })
    }
}

/// Where and how to reach the store.
#[derive(Clone, Debug)]
pub struct Config {
    /// `http(s)://host[:port]`, without a path.
    pub endpoint: reqwest::Url,
    pub region: String,
    pub credentials: Credentials,
}

impl Config {
    /// The endpoint from `--s3-endpoint` (default AWS for the region), the region from
    /// `AWS_REGION` or `AWS_DEFAULT_REGION` (default `us-east-1`), credentials from the
    /// environment.
    pub fn from_env(endpoint: Option<&str>) -> anyhow::Result<Self> {
        let credentials = Credentials::from_env()?;
        let region = ["AWS_REGION", "AWS_DEFAULT_REGION"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|r| !r.trim().is_empty()))
            .unwrap_or_else(|| "us-east-1".into());
        let endpoint = match endpoint {
            Some(e) => parse_endpoint(e)?,
            None => parse_endpoint(&format!("https://s3.{region}.amazonaws.com"))?,
        };
        Ok(Self {
            endpoint,
            region,
            credentials,
        })
    }
}

/// Parses `--s3-endpoint`: `http(s)://host[:port]` and nothing more. A path, a query, a
/// fragment or a user name would be sent with every request without being signed (the signer
/// signs the bucket and key as the whole path and an empty query), so they are refused.
fn parse_endpoint(endpoint: &str) -> anyhow::Result<reqwest::Url> {
    let trimmed = endpoint.trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed)
        .with_context(|| format!("invalid --s3-endpoint {endpoint:?}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!(
            "invalid --s3-endpoint {endpoint:?}: it must look like https://host[:port], without a path, query, fragment or user name"
        );
    }
    Ok(url)
}

/// A bucket and key prefix in a store.
pub struct Store {
    http: reqwest::Client,
    config: Config,
    pub bucket: String,
    /// Without leading or trailing `/`; may be empty.
    pub prefix: String,
}

/// Splits `s3://bucket/prefix` into the bucket and the prefix.
pub fn parse_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("s3://")?;
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let valid = (3..=63).contains(&bucket.len())
        && bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    valid.then(|| (bucket.to_string(), prefix.trim_matches('/').to_string()))
}

impl Store {
    /// `http` must not carry the TideDB token: it is a client of its own.
    pub fn new(http: reqwest::Client, config: Config, bucket: String, prefix: String) -> Self {
        Self {
            http,
            config,
            bucket,
            prefix,
        }
    }

    /// `s3://bucket/prefix/key`, for messages.
    pub fn display(&self, key: &str) -> String {
        format!("s3://{}/{}", self.bucket, self.full_key(key))
    }

    fn full_key(&self, key: &str) -> String {
        if self.prefix.is_empty() {
            key.to_string()
        } else {
            format!("{}/{key}", self.prefix)
        }
    }

    /// The request for an object, signed. `payload_hash` is the hex SHA-256 of the body or
    /// [`UNSIGNED_PAYLOAD`].
    fn request(
        &self,
        method: reqwest::Method,
        key: &str,
        payload_hash: &str,
    ) -> reqwest::RequestBuilder {
        let path = format!("/{}/{}", self.bucket, uri_encode(&self.full_key(key)));
        let mut url = self.config.endpoint.clone();
        url.set_path(&path);
        let host = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let amz_date = amz_date(SystemTime::now());
        let auth = authorization(
            &self.config.credentials,
            &self.config.region,
            &Request {
                method: method.as_str(),
                host: &host,
                path: &path,
                query: "",
                headers: &[],
                payload_hash,
                amz_date: &amz_date,
            },
        );
        let mut req = self
            .http
            .request(method, url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header(reqwest::header::AUTHORIZATION, sensitive(&auth));
        if let Some(token) = &self.config.credentials.session_token {
            req = req.header("x-amz-security-token", sensitive(token));
        }
        req
    }

    /// Uploads a small object whose body is known.
    pub async fn put_bytes(&self, key: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let hash = hex(digest::digest(&digest::SHA256, &body).as_ref());
        let resp = self
            .request(reqwest::Method::PUT, key, &hash)
            .body(body)
            .send()
            .await
            .map_err(|e| self.unreachable(&e))?;
        self.check(resp, key, "upload").await.map(|_| ())
    }

    /// Uploads a streamed body of exactly `len` bytes.
    pub async fn put_stream(&self, key: &str, len: u64, body: reqwest::Body) -> anyhow::Result<()> {
        if len > MAX_PUT_BYTES {
            bail!(
                "{} is {len} bytes; one upload to object storage is at most {MAX_PUT_BYTES} bytes",
                self.display(key)
            );
        }
        let resp = self
            .request(reqwest::Method::PUT, key, UNSIGNED_PAYLOAD)
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(body)
            .send()
            .await
            .map_err(|e| self.unreachable(&e))?;
        self.check(resp, key, "upload").await.map(|_| ())
    }

    /// Downloads an object; `None` if it does not exist.
    pub async fn get(&self, key: &str) -> anyhow::Result<Option<reqwest::Response>> {
        let resp = self
            .request(reqwest::Method::GET, key, &hex(&empty_hash()))
            .send()
            .await
            .map_err(|e| self.unreachable(&e))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.check(resp, key, "download").await.map(Some)
    }

    fn unreachable(&self, e: &reqwest::Error) -> anyhow::Error {
        anyhow!(
            "cannot reach object storage at {}: {}",
            self.config.endpoint,
            crate::root_cause(e)
        )
    }

    /// Turns an error answer into an error with S3's code and message.
    async fn check(
        &self,
        resp: reqwest::Response,
        key: &str,
        what: &str,
    ) -> anyhow::Result<reqwest::Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        let field = |name: &str| {
            let open = format!("<{name}>");
            let start = body.find(&open)? + open.len();
            let end = body[start..].find(&format!("</{name}>"))? + start;
            Some(body[start..end].to_string())
        };
        let mut msg = format!(
            "{what} of {} failed: HTTP {}",
            self.display(key),
            status.as_u16()
        );
        if let Some(code) = field("Code") {
            msg.push_str(&format!(" {code}"));
        }
        if let Some(m) = field("Message") {
            msg.push_str(&format!(": {m}"));
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            msg.push_str(" (S3 also answers 403 for a missing object when the credentials may not list the bucket)");
        }
        Err(anyhow!(msg))
    }
}

fn sensitive(v: &str) -> reqwest::header::HeaderValue {
    let mut v = reqwest::header::HeaderValue::from_str(v).expect("ASCII header value");
    v.set_sensitive(true);
    v
}

/// The parts of a request that are signed.
pub struct Request<'a> {
    pub method: &'a str,
    pub host: &'a str,
    /// Already URI-encoded.
    pub path: &'a str,
    /// Already canonical (sorted, encoded); empty for none.
    pub query: &'a str,
    /// Further headers to sign, lowercase names.
    pub headers: &'a [(&'a str, &'a str)],
    pub payload_hash: &'a str,
    /// `YYYYMMDDTHHMMSSZ`.
    pub amz_date: &'a str,
}

/// The `Authorization` header value for a request (AWS Signature Version 4, service `s3`).
pub fn authorization(creds: &Credentials, region: &str, req: &Request) -> String {
    let mut headers: Vec<(String, String)> = vec![
        ("host".into(), req.host.into()),
        ("x-amz-content-sha256".into(), req.payload_hash.into()),
        ("x-amz-date".into(), req.amz_date.into()),
    ];
    if let Some(token) = &creds.session_token {
        headers.push(("x-amz-security-token".into(), token.clone()));
    }
    headers.extend(
        req.headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())),
    );
    headers.sort();
    let signed: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
    let signed = signed.join(";");
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed}\n{}",
        req.method, req.path, req.query, req.payload_hash
    );
    let date = &req.amz_date[..8];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        req.amz_date,
        hex(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref())
    );
    let key = [date, region, "s3", "aws4_request"].iter().fold(
        format!("AWS4{}", creds.secret_key).into_bytes(),
        |k, part| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &k), part.as_bytes())
                .as_ref()
                .to_vec()
        },
    );
    let signature = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), to_sign.as_bytes());
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
        creds.access_key,
        hex(signature.as_ref())
    )
}

/// Percent-encodes an object key for the URL path: everything but unreserved characters and
/// `/`.
pub fn uri_encode(key: &str) -> String {
    key.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn empty_hash() -> Vec<u8> {
    digest::digest(&digest::SHA256, b"").as_ref().to_vec()
}

/// `YYYYMMDDTHHMMSSZ` in UTC.
pub fn amz_date(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let s = secs % 86_400;
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// The calendar date of a day count since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The "GET Object" example of the AWS documentation, "Signature Calculations for the
    /// Authorization Header: Transferring Payload in a Single Chunk".
    #[test]
    fn signature_matches_the_aws_example() {
        let creds = Credentials {
            access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        };
        let req = Request {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/test.txt",
            query: "",
            headers: &[("range", "bytes=0-9")],
            payload_hash: &hex(&empty_hash()),
            amz_date: "20130524T000000Z",
        };
        assert_eq!(
            authorization(&creds, "us-east-1", &req),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/20130524/us-east-1/s3/aws4_request, \
                 SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
                 Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
                creds.access_key
            )
        );
    }

    #[test]
    fn endpoint_is_scheme_host_and_port_only() {
        for ok in [
            "http://127.0.0.1:7070",
            "https://s3.eu-west-1.amazonaws.com/",
            "http://[::1]:9000",
        ] {
            let url = parse_endpoint(ok).unwrap();
            assert_eq!(url.path(), "/", "{ok}");
        }
        for bad in [
            "https://s3.example.com/bucket",
            "https://s3.example.com/?x-id=1",
            "https://s3.example.com?x-id=1",
            "https://s3.example.com/?",
            "https://s3.example.com/#frag",
            "https://s3.example.com#",
            "https://user@s3.example.com",
            "https://user:pass@s3.example.com",
            "ftp://s3.example.com",
            "s3.example.com",
        ] {
            let err = parse_endpoint(bad).unwrap_err();
            assert!(
                format!("{err:#}").contains("invalid --s3-endpoint"),
                "{bad}: {err:#}"
            );
        }
    }

    #[test]
    fn dates_and_urls() {
        assert_eq!(amz_date(UNIX_EPOCH), "19700101T000000Z");
        assert_eq!(
            amz_date(UNIX_EPOCH + Duration::from_secs(1_369_353_600)),
            "20130524T000000Z"
        );
        assert_eq!(
            amz_date(UNIX_EPOCH + Duration::from_secs(951_782_400 + 3_661)),
            "20000229T010101Z"
        );
        assert_eq!(
            parse_url("s3://backups/tidedb/prod/"),
            Some(("backups".into(), "tidedb/prod".into()))
        );
        assert_eq!(
            parse_url("s3://backups"),
            Some(("backups".into(), "".into()))
        );
        assert_eq!(parse_url("s3://Bad_Bucket/x"), None);
        assert_eq!(parse_url("/tmp/x"), None);
        assert_eq!(uri_encode("a b/c+d~e"), "a%20b/c%2Bd~e");
        assert!(
            !format!(
                "{:?}",
                Credentials {
                    access_key: "a".into(),
                    secret_key: "secret".into(),
                    session_token: None
                }
            )
            .contains("secret")
        );
    }
}
