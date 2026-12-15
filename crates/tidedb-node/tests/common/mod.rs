//! Shared helpers for the node integration tests.
#![allow(dead_code)]

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use tidedb_node::Config;
use tidedb_node::config::WalSync;

/// A configuration with fast timings for tests, listening on free ports.
pub fn test_config(data_dir: &Path) -> Config {
    let mut c = Config::with_data_dir(data_dir);
    c.listen = "127.0.0.1:0".into();
    c.peer_listen = "127.0.0.1:0".into();
    c.wal_sync = WalSync::Interval;
    c.unsafe_no_fsync = true;
    c.request_timeout_ms = 1_000;
    c.gossip_interval_ms = 50;
    c.failure_timeout_ms = 600;
    c.hint_interval_ms = 100;
    c.repair_interval_secs = 0;
    c.repair_pause_ms = 0;
    c.drain_timeout_ms = 2_000;
    c.memtable_bytes = 256 * 1024;
    c
}

/// Polls `check` until it returns true or `timeout` passes.
pub async fn eventually<F, Fut>(timeout: Duration, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if check().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Minimal HTTP client for the public API.
#[derive(Clone)]
pub struct Client {
    pub http: reqwest::Client,
    pub base: String,
}

pub struct Resp {
    pub status: u16,
    pub body: Vec<u8>,
    pub timestamp: Option<String>,
}

impl Resp {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text()))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn error_code(&self) -> String {
        self.json()["error"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }
}

pub fn encode(key: &str) -> String {
    key.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Client {
    pub fn new(addr: impl std::fmt::Display) -> Self {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tidedb_node::tls::plain_client_config())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            http,
            base: format!("http://{addr}"),
        }
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Resp {
        let r = req.send().await.expect("request failed");
        let status = r.status().as_u16();
        let timestamp = r
            .headers()
            .get("x-tidedb-timestamp")
            .map(|v| v.to_str().unwrap().to_string());
        Resp {
            status,
            body: r.bytes().await.unwrap().to_vec(),
            timestamp,
        }
    }

    async fn try_send(&self, req: reqwest::RequestBuilder) -> Option<Resp> {
        let r = req.send().await.ok()?;
        let status = r.status().as_u16();
        let timestamp = r
            .headers()
            .get("x-tidedb-timestamp")
            .map(|v| v.to_str().unwrap().to_string());
        Some(Resp {
            status,
            body: r.bytes().await.ok()?.to_vec(),
            timestamp,
        })
    }

    fn kv_url(&self, key: &str, cl: Option<&str>) -> String {
        let mut url = format!("{}/v1/kv/{}", self.base, encode(key));
        if let Some(cl) = cl {
            url.push_str(&format!("?consistency={cl}"));
        }
        url
    }

    pub async fn put(&self, key: &str, value: impl Into<Vec<u8>>, cl: Option<&str>) -> Resp {
        self.send(self.http.put(self.kv_url(key, cl)).body(value.into()))
            .await
    }
    pub async fn get(&self, key: &str, cl: Option<&str>) -> Resp {
        self.send(self.http.get(self.kv_url(key, cl))).await
    }
    pub async fn delete(&self, key: &str, cl: Option<&str>) -> Resp {
        self.send(self.http.delete(self.kv_url(key, cl))).await
    }
    pub async fn try_put(
        &self,
        key: &str,
        value: impl Into<Vec<u8>>,
        cl: Option<&str>,
    ) -> Option<Resp> {
        self.try_send(self.http.put(self.kv_url(key, cl)).body(value.into()))
            .await
    }
    pub async fn try_get(&self, key: &str, cl: Option<&str>) -> Option<Resp> {
        self.try_send(self.http.get(self.kv_url(key, cl))).await
    }
    pub async fn get_path(&self, path: &str) -> Resp {
        self.send(self.http.get(format!("{}{path}", self.base)))
            .await
    }
    pub async fn try_get_path(&self, path: &str) -> Option<Resp> {
        self.try_send(self.http.get(format!("{}{path}", self.base)))
            .await
    }
    pub async fn post(&self, path: &str) -> Resp {
        self.send(self.http.post(format!("{}{path}", self.base)))
            .await
    }
}

pub mod cluster;
