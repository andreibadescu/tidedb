//! `tidedb bench`: a closed-loop load generator. `concurrency` workers each send one request
//! at a time until `ops` requests have been sent, spread over the given nodes. Latency is
//! recorded in an HDR histogram for accurate percentiles.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::Args;
use hdrhistogram::Histogram;

use crate::{base_url, build_client, http_builder, kv_url};

#[derive(Args, Debug, Clone)]
pub struct BenchArgs {
    /// Total number of requests.
    #[arg(long, default_value_t = 10_000)]
    ops: u64,
    /// Requests in flight at once.
    #[arg(long, default_value_t = 32)]
    concurrency: usize,
    /// Value size in bytes.
    #[arg(long, default_value_t = 100)]
    value_size: usize,
    /// Fraction of requests that are writes (0.0 to 1.0); the rest are reads.
    #[arg(long, default_value_t = 0.5)]
    write_ratio: f64,
    /// Number of distinct keys [default: --ops].
    #[arg(long)]
    keys: Option<u64>,
    /// Consistency level for every request.
    #[arg(long, short = 'c', default_value = "quorum")]
    consistency: String,
    /// Comma-separated nodes to spread requests over [default: --node].
    #[arg(long, value_delimiter = ',')]
    nodes: Vec<String>,
}

#[derive(Default)]
struct Counts {
    writes: u64,
    reads: u64,
    not_found: u64,
    errors: u64,
    first_error: Option<String>,
}

pub async fn run(
    args: BenchArgs,
    default_node: &str,
    ca_cert: Option<&Path>,
    token: Option<&str>,
    timeout: Duration,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        (0.0..=1.0).contains(&args.write_ratio),
        "--write-ratio must be between 0.0 and 1.0"
    );
    anyhow::ensure!(
        args.concurrency > 0 && args.ops > 0,
        "--ops and --concurrency must be positive"
    );
    let nodes: Vec<String> = if args.nodes.is_empty() {
        vec![base_url(default_node)]
    } else {
        args.nodes.iter().map(|n| base_url(n)).collect()
    };
    let keys = args.keys.unwrap_or(args.ops).max(1);
    let http = build_client(
        http_builder(&nodes, ca_cert, token)?
            .timeout(timeout)
            .pool_max_idle_per_host(args.concurrency)
            .tcp_nodelay(true),
    )?;
    println!(
        "bench: {} ops ({:.0}% writes), concurrency {}, value {} B, {} keys, consistency {}, {} node(s)",
        args.ops,
        args.write_ratio * 100.0,
        args.concurrency,
        args.value_size,
        keys,
        args.consistency,
        nodes.len()
    );
    let next = Arc::new(AtomicU64::new(0));
    let value: Arc<Vec<u8>> = Arc::new(
        (0..args.value_size)
            .map(|i| b'a' + (i % 26) as u8)
            .collect(),
    );
    let started = Instant::now();
    let workers: Vec<_> = (0..args.concurrency)
        .map(|_| {
            let (http, nodes, next, value, cl) = (
                http.clone(),
                nodes.clone(),
                next.clone(),
                value.clone(),
                args.consistency.clone(),
            );
            let (ops, write_ratio) = (args.ops, args.write_ratio);
            tokio::spawn(async move {
                let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3).unwrap();
                let mut counts = Counts::default();
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    if n >= ops {
                        break;
                    }
                    let key = format!("bench-{}", splitmix(n) % keys);
                    let url = kv_url(&nodes[n as usize % nodes.len()], &key, Some(&cl));
                    let write = (splitmix(n ^ 0xabcdef) as f64 / u64::MAX as f64) < write_ratio;
                    let t = Instant::now();
                    let result = if write {
                        http.put(url).body(value.as_ref().clone()).send().await
                    } else {
                        http.get(url).send().await
                    };
                    let status = match result {
                        Ok(r) => {
                            let s = r.status().as_u16();
                            let _ = r.bytes().await;
                            Ok(s)
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    hist.saturating_record(t.elapsed().as_micros() as u64);
                    if write {
                        counts.writes += 1
                    } else {
                        counts.reads += 1
                    }
                    match status {
                        Ok(200) => {}
                        Ok(404) if !write => counts.not_found += 1,
                        Ok(s) => {
                            counts.errors += 1;
                            counts.first_error.get_or_insert(format!("HTTP {s}"));
                        }
                        Err(e) => {
                            counts.errors += 1;
                            counts.first_error.get_or_insert(e);
                        }
                    }
                }
                (hist, counts)
            })
        })
        .collect();
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3).unwrap();
    let mut total = Counts::default();
    for w in workers {
        let (h, c) = w.await?;
        hist.add(&h).ok();
        total.writes += c.writes;
        total.reads += c.reads;
        total.not_found += c.not_found;
        total.errors += c.errors;
        if total.first_error.is_none() {
            total.first_error = c.first_error;
        }
    }
    let secs = started.elapsed().as_secs_f64();
    let ms = |q: f64| hist.value_at_quantile(q) as f64 / 1000.0;
    println!(
        "throughput: {:.0} ops/s ({} ops in {secs:.2} s)",
        args.ops as f64 / secs,
        args.ops
    );
    println!(
        "latency:    p50 {:.2} ms   p95 {:.2} ms   p99 {:.2} ms   max {:.2} ms",
        ms(0.50),
        ms(0.95),
        ms(0.99),
        hist.max() as f64 / 1000.0
    );
    println!(
        "requests:   {} writes, {} reads ({} not found)",
        total.writes, total.reads, total.not_found
    );
    println!("errors:     {}", total.errors);
    if let Some(e) = total.first_error {
        println!("first error: {e}");
    }
    Ok(())
}

/// A fast, well-mixed hash so keys and the read/write choice look random but are reproducible.
fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
