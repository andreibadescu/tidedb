//! Chaos test: writers keep writing at `quorum` while nodes are crashed, stopped and restarted
//! at random. Afterwards every node runs repair, and every acknowledged write must be readable
//! at `quorum` with its own value or a newer one.
//!
//! Ignored by default (it runs for a while):
//!     cargo test -p tidekv-node --test chaos -- --ignored --nocapture
//! Reproduce a run with `CHAOS_SEED=<seed>`; tune the length with `CHAOS_SECS`.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::cluster::TestCluster;
use common::{Client, Resp};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use tidekv_types::Timestamp;

const NODES: usize = 5;
const KEYS: u64 = 300;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long-running; run with --ignored"]
async fn chaos() {
    let seed: u64 = std::env::var("CHAOS_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(rand::random);
    let secs: u64 = std::env::var("CHAOS_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    println!("chaos: seed {seed}, {secs}s, {NODES} nodes, {KEYS} keys");
    let mut rng = StdRng::seed_from_u64(seed);
    let mut c = TestCluster::start(NODES).await;
    let addrs: Arc<Vec<String>> =
        Arc::new(c.configs.iter().map(|cfg| cfg.listen.clone()).collect());

    let stop = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let successes = Arc::new(AtomicUsize::new(0));
    let writers: Vec<_> = (0..6u64)
        .map(|w| {
            let (stop, attempts, successes, addrs) = (
                stop.clone(),
                attempts.clone(),
                successes.clone(),
                addrs.clone(),
            );
            tokio::spawn(async move {
                let clients: Vec<Client> = addrs.iter().map(Client::new).collect();
                let mut rng = StdRng::seed_from_u64(seed ^ (w + 1));
                // key -> highest acknowledged timestamp
                let mut acked: HashMap<String, Timestamp> = HashMap::new();
                let mut i = 0u64;
                while !stop.load(Ordering::SeqCst) {
                    let key = format!("chaos-{}", rng.random_range(0..KEYS));
                    let client = &clients[rng.random_range(0..clients.len())];
                    attempts.fetch_add(1, Ordering::SeqCst);
                    if let Some(r) = client
                        .try_put(&key, format!("w{w}-{i}"), Some("quorum"))
                        .await
                        && r.status == 200
                    {
                        successes.fetch_add(1, Ordering::SeqCst);
                        let ts: Timestamp =
                            r.json()["timestamp"].as_str().unwrap().parse().unwrap();
                        let e = acked.entry(key).or_insert(ts);
                        *e = (*e).max(ts);
                    }
                    i += 1;
                }
                acked
            })
        })
        .collect();

    // Chaos: at most one node down at a time, so quorum (2 of 3) stays possible.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut events = Vec::new();
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(rng.random_range(300..1200))).await;
        let victim = rng.random_range(0..NODES);
        if rng.random_bool(0.6) {
            c.crash(victim).await;
            events.push(format!("crash {victim}"));
        } else {
            c.stop(victim).await;
            events.push(format!("stop {victim}"));
        }
        tokio::time::sleep(Duration::from_millis(rng.random_range(200..1500))).await;
        c.restart(victim).await;
    }
    stop.store(true, Ordering::SeqCst);
    let mut acked: HashMap<String, Timestamp> = HashMap::new();
    for w in writers {
        for (k, ts) in w.await.unwrap() {
            let e = acked.entry(k).or_insert(ts);
            *e = (*e).max(ts);
        }
    }
    println!("chaos: {} events: {}", events.len(), events.join(", "));
    println!(
        "chaos: {} write attempts, {} acknowledged, {} distinct keys",
        attempts.load(Ordering::SeqCst),
        successes.load(Ordering::SeqCst),
        acked.len()
    );
    assert!(
        c.wait_converged(Duration::from_secs(20)).await,
        "cluster did not converge after the chaos"
    );

    for i in 0..NODES {
        let r = c.client(i).post("/v1/admin/repair").await;
        assert_eq!(r.status, 202, "{}", r.text());
        println!("chaos: repair on node {i}: {}", r.text());
    }

    let mut lost = Vec::new();
    for (key, want) in &acked {
        let r: Resp = c
            .client(rng.random_range(0..NODES))
            .get(key, Some("quorum"))
            .await;
        let got = r
            .timestamp
            .as_deref()
            .and_then(|t| t.parse::<Timestamp>().ok());
        if r.status != 200 || got.is_none_or(|g| g < *want) {
            lost.push(format!(
                "{key}: acknowledged {want}, read {} {:?}",
                r.status, got
            ));
        }
    }
    assert!(
        lost.is_empty(),
        "{} acknowledged writes lost (seed {seed}): {:?}",
        lost.len(),
        &lost[..lost.len().min(10)]
    );
    println!(
        "chaos: all {} acknowledged keys read back at quorum with their value or a newer one",
        acked.len()
    );
    c.shutdown().await;
}
