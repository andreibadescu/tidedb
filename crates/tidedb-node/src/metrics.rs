//! Prometheus metrics, in the text exposition format (version 0.0.4).
//!
//! In plain words: Prometheus pulls ("scrapes") a plain-text page of numbers from each node
//! every few seconds. *Counters* only go up (requests served), *gauges* go up and down
//! (members down), and *histograms* count observations into buckets so that percentiles can
//! be computed later (p99 latency). Counters are updated on the request path with atomic
//! increments; gauges about storage, membership and hints are computed when `/metrics` is
//! requested, so the request path stays untouched.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Latency buckets in seconds: sub-millisecond in-memory reads up to the request timeout.
pub const LATENCY_BUCKETS: &[f64] = &[
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[derive(Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn inc(&self) {
        self.add(1);
    }
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// A counter family with labels, e.g. `tidedb_requests_total{op="put",status="ok"}`.
#[derive(Default)]
pub struct CounterVec(Mutex<BTreeMap<Vec<String>, u64>>);

impl CounterVec {
    pub fn inc(&self, labels: &[&str]) {
        *self
            .0
            .lock()
            .unwrap()
            .entry(labels.iter().map(|s| s.to_string()).collect())
            .or_default() += 1;
    }
    pub fn get(&self, labels: &[&str]) -> u64 {
        let key: Vec<String> = labels.iter().map(|s| s.to_string()).collect();
        self.0.lock().unwrap().get(&key).copied().unwrap_or(0)
    }
    /// Makes the series for `labels` appear (with value 0) before it is first incremented.
    pub fn touch(&self, labels: &[&str]) {
        self.0
            .lock()
            .unwrap()
            .entry(labels.iter().map(|s| s.to_string()).collect())
            .or_default();
    }
    fn snapshot(&self) -> Vec<(Vec<String>, u64)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }
}

/// A histogram with fixed buckets. Bucket counts are stored per bucket and made cumulative
/// when rendered, as the format requires.
pub struct Histogram {
    buckets: &'static [f64],
    counts: Vec<AtomicU64>,
    count: AtomicU64,
    sum_nanos: AtomicU64,
}

impl Histogram {
    pub fn new(buckets: &'static [f64]) -> Self {
        Self {
            buckets,
            counts: buckets.iter().map(|_| AtomicU64::new(0)).collect(),
            count: AtomicU64::new(0),
            sum_nanos: AtomicU64::new(0),
        }
    }

    pub fn observe(&self, d: Duration) {
        let secs = d.as_secs_f64();
        if let Some(i) = self.buckets.iter().position(|b| secs <= *b) {
            self.counts[i].fetch_add(1, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_nanos
            .fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}

/// A histogram family with labels.
pub struct HistogramVec {
    buckets: &'static [f64],
    by_labels: Mutex<BTreeMap<Vec<String>, Arc<Histogram>>>,
}

impl HistogramVec {
    pub fn new(buckets: &'static [f64]) -> Self {
        Self {
            buckets,
            by_labels: Mutex::new(BTreeMap::new()),
        }
    }
    pub fn with(&self, labels: &[&str]) -> Arc<Histogram> {
        self.by_labels
            .lock()
            .unwrap()
            .entry(labels.iter().map(|s| s.to_string()).collect())
            .or_insert_with(|| Arc::new(Histogram::new(self.buckets)))
            .clone()
    }
    fn snapshot(&self) -> Vec<(Vec<String>, Arc<Histogram>)> {
        self.by_labels
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// All metrics a node updates while it runs.
pub struct Metrics {
    pub requests: CounterVec,
    pub request_duration: HistogramVec,
    pub replica_requests: CounterVec,
    /// Failed or timed-out TLS handshakes by API (`client`, `peer`); only APIs that use TLS.
    pub tls_handshake_failures: CounterVec,
    /// Client requests refused by authentication, by reason; only with a token file.
    pub auth_failures: CounterVec,
    pub hints_stored: Counter,
    pub hints_delivered: Counter,
    pub hints_dropped: Counter,
    pub read_repairs: Counter,
    pub repair_ranges_compared: Counter,
    pub repair_records_transferred: Counter,
    pub gossip_rounds: Counter,
    pub clock_drift_warnings: Counter,
    start_time: f64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            requests: CounterVec::default(),
            request_duration: HistogramVec::new(LATENCY_BUCKETS),
            replica_requests: CounterVec::default(),
            tls_handshake_failures: CounterVec::default(),
            auth_failures: CounterVec::default(),
            hints_stored: Counter::default(),
            hints_delivered: Counter::default(),
            hints_dropped: Counter::default(),
            read_repairs: Counter::default(),
            repair_ranges_compared: Counter::default(),
            repair_records_transferred: Counter::default(),
            gossip_rounds: Counter::default(),
            clock_drift_warnings: Counter::default(),
            start_time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
        }
    }

    /// Records one client request coordinated by this node.
    pub fn observe_request(&self, op: &str, status: &str, elapsed: Duration) {
        self.requests.inc(&[op, status]);
        self.request_duration.with(&[op]).observe(elapsed);
    }

    /// Writes the counters and histograms of this registry.
    pub fn render_into(&self, out: &mut Exposition) {
        out.family(
            "tidedb_requests_total",
            "counter",
            "Client requests coordinated by this node, by operation and outcome.",
        );
        for (l, v) in self.requests.snapshot() {
            out.sample(
                "tidedb_requests_total",
                &[("op", &l[0]), ("status", &l[1])],
                v as f64,
            );
        }
        out.family(
            "tidedb_request_duration_seconds",
            "histogram",
            "Latency of client requests coordinated by this node.",
        );
        for (l, h) in self.request_duration.snapshot() {
            out.histogram("tidedb_request_duration_seconds", &[("op", &l[0])], &h);
        }
        out.family(
            "tidedb_replica_requests_total",
            "counter",
            "Requests to replicas (including this node), by kind and result.",
        );
        for (l, v) in self.replica_requests.snapshot() {
            out.sample(
                "tidedb_replica_requests_total",
                &[("kind", &l[0]), ("result", &l[1])],
                v as f64,
            );
        }
        out.family(
            "tidedb_tls_handshake_failures_total",
            "counter",
            "Failed or timed-out TLS handshakes, by API (client or peer). Only APIs that use TLS.",
        );
        for (l, v) in self.tls_handshake_failures.snapshot() {
            out.sample(
                "tidedb_tls_handshake_failures_total",
                &[("api", &l[0])],
                v as f64,
            );
        }
        let auth_failures = self.auth_failures.snapshot();
        if !auth_failures.is_empty() {
            out.family(
                "tidedb_auth_failures_total",
                "counter",
                "Client requests refused by authentication, by reason (missing, invalid or forbidden).",
            );
            for (l, v) in auth_failures {
                out.sample("tidedb_auth_failures_total", &[("reason", &l[0])], v as f64);
            }
        }
        let counters: [(&str, &str, &Counter); 8] = [
            (
                "tidedb_hints_stored_total",
                "Hints stored for replicas that could not be reached.",
                &self.hints_stored,
            ),
            (
                "tidedb_hints_delivered_total",
                "Hints delivered to replicas that came back.",
                &self.hints_delivered,
            ),
            (
                "tidedb_hints_dropped_total",
                "Hints dropped because they expired or the hint file was full.",
                &self.hints_dropped,
            ),
            (
                "tidedb_read_repairs_total",
                "Stale replicas updated by read repair.",
                &self.read_repairs,
            ),
            (
                "tidedb_repair_ranges_compared_total",
                "(range, peer) pairs compared by anti-entropy repair.",
                &self.repair_ranges_compared,
            ),
            (
                "tidedb_repair_records_transferred_total",
                "Records copied by anti-entropy repair, in either direction.",
                &self.repair_records_transferred,
            ),
            (
                "tidedb_gossip_rounds_total",
                "Gossip rounds run by this node.",
                &self.gossip_rounds,
            ),
            (
                "tidedb_clock_drift_warnings_total",
                "Received timestamps further ahead of the local clock than --max-clock-drift-ms.",
                &self.clock_drift_warnings,
            ),
        ];
        for (name, help, c) in counters {
            out.family(name, "counter", help);
            out.sample(name, &[], c.get() as f64);
        }
        out.family(
            "tidedb_process_start_time_seconds",
            "gauge",
            "Start time of the process, in seconds since the Unix epoch.",
        );
        out.sample("tidedb_process_start_time_seconds", &[], self.start_time);
    }
}

/// Builder for the text exposition format.
#[derive(Default)]
pub struct Exposition(String);

impl Exposition {
    pub fn family(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
    }

    pub fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.0.push_str(name);
        if !labels.is_empty() {
            self.0.push('{');
            for (i, (k, v)) in labels.iter().enumerate() {
                if i > 0 {
                    self.0.push(',');
                }
                let v = v
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
                let _ = write!(self.0, "{k}=\"{v}\"");
            }
            self.0.push('}');
        }
        let _ = writeln!(self.0, " {value}");
    }

    /// A gauge family with a single sample.
    pub fn gauge(&mut self, name: &str, help: &str, value: f64) {
        self.family(name, "gauge", help);
        self.sample(name, &[], value);
    }

    pub fn histogram(&mut self, name: &str, labels: &[(&str, &str)], h: &Histogram) {
        let mut cumulative = 0;
        let bucket = format!("{name}_bucket");
        for (i, le) in h.buckets.iter().enumerate() {
            cumulative += h.counts[i].load(Ordering::Relaxed);
            let le = le.to_string();
            let mut l = labels.to_vec();
            l.push(("le", &le));
            self.sample(&bucket, &l, cumulative as f64);
        }
        let count = h.count.load(Ordering::Relaxed);
        let mut l = labels.to_vec();
        l.push(("le", "+Inf"));
        self.sample(&bucket, &l, count as f64);
        self.sample(
            &format!("{name}_sum"),
            labels,
            h.sum_nanos.load(Ordering::Relaxed) as f64 / 1e9,
        );
        self.sample(&format!("{name}_count"), labels, count as f64);
    }

    pub fn finish(self) -> String {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_counters_and_histograms() {
        let m = Metrics::new();
        m.observe_request("put", "ok", Duration::from_micros(300));
        m.observe_request("put", "ok", Duration::from_millis(3));
        m.observe_request("get", "not_found", Duration::from_secs(20));
        m.hints_stored.add(2);
        let mut out = Exposition::default();
        m.render_into(&mut out);
        let text = out.finish();
        assert!(
            text.contains("# TYPE tidedb_requests_total counter\n"),
            "{text}"
        );
        assert!(text.contains("tidedb_requests_total{op=\"put\",status=\"ok\"} 2\n"));
        assert!(text.contains("tidedb_requests_total{op=\"get\",status=\"not_found\"} 1\n"));
        assert!(
            text.contains("tidedb_request_duration_seconds_bucket{op=\"put\",le=\"0.0005\"} 1\n")
        );
        assert!(
            text.contains("tidedb_request_duration_seconds_bucket{op=\"put\",le=\"0.005\"} 2\n")
        );
        assert!(
            text.contains("tidedb_request_duration_seconds_bucket{op=\"put\",le=\"+Inf\"} 2\n")
        );
        assert!(text.contains("tidedb_request_duration_seconds_count{op=\"put\"} 2\n"));
        // 20 s is above every bucket: counted only in +Inf.
        assert!(text.contains("tidedb_request_duration_seconds_bucket{op=\"get\",le=\"10\"} 0\n"));
        assert!(
            text.contains("tidedb_request_duration_seconds_bucket{op=\"get\",le=\"+Inf\"} 1\n")
        );
        assert!(text.contains("tidedb_hints_stored_total 2\n"));
        assert!(text.contains("# TYPE tidedb_tls_handshake_failures_total counter\n"));
        assert!(!text.contains("tidedb_tls_handshake_failures_total{"));
        m.tls_handshake_failures.touch(&["client"]);
        m.tls_handshake_failures.touch(&["peer"]);
        m.tls_handshake_failures.inc(&["peer"]);
        let mut out = Exposition::default();
        m.render_into(&mut out);
        let text = out.finish();
        assert!(text.contains("tidedb_tls_handshake_failures_total{api=\"client\"} 0\n"));
        assert!(text.contains("tidedb_tls_handshake_failures_total{api=\"peer\"} 1\n"));
    }

    #[test]
    fn escapes_label_values() {
        let mut out = Exposition::default();
        out.sample("x", &[("v", "a\"b\\c\nd")], 1.0);
        assert_eq!(out.finish(), "x{v=\"a\\\"b\\\\c\\nd\"} 1\n");
    }
}
