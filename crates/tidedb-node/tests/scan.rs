//! Paged scans (`GET /v1/scan`): every key once, in token order, merged from the replicas.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use common::cluster::TestCluster;
use common::{Client, Resp, eventually};
use serde_json::Value;
use tidedb_types::{Record, Timestamp};

const DEADLINE: Duration = Duration::from_secs(20);

fn path(cursor: Option<&str>, query: &str) -> String {
    match cursor {
        Some(c) => format!("/v1/scan?cursor={c}&{query}"),
        None => format!("/v1/scan?{query}"),
    }
}

/// Follows `next` from `cursor` until the end of the ring, checking each page. Returns every
/// record in order and the number of pages.
async fn scan_all(client: &Client, cursor: Option<String>, query: &str) -> (Vec<Value>, usize) {
    let (mut records, mut pages, mut cursor) = (Vec::new(), 0, cursor);
    loop {
        let r = client.get_path(&path(cursor.as_deref(), query)).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let page = r.json();
        records.extend(page["records"].as_array().unwrap().iter().cloned());
        pages += 1;
        match page["next"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => return (records, pages),
        }
    }
}

fn key_of(record: &Value) -> String {
    record["key"].as_str().unwrap().to_string()
}

fn value_of(record: &Value) -> Vec<u8> {
    BASE64
        .decode(record["value"].as_str().unwrap())
        .expect("values are base64")
}

/// The keys of a scan, checking that each appears once and that they are in strictly
/// increasing `(token, key)` order.
fn keys_in_order(records: &[Value]) -> Vec<String> {
    let keys: Vec<String> = records.iter().map(key_of).collect();
    let positions: Vec<(u64, &str)> = keys
        .iter()
        .map(|k| (tidedb_storage::token(k.as_bytes()), k.as_str()))
        .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "keys out of order or repeated"
    );
    keys
}

async fn put_all(c: &TestCluster, keys: &[String], cl: &str) {
    // One client (and connection pool) per node, shared by the writes.
    let clients: Vec<Client> = (0..c.nodes.len()).map(|i| c.client(i)).collect();
    for chunk in keys.chunks(50) {
        let writes = chunk.iter().enumerate().map(|(i, k)| {
            let client = clients[i % clients.len()].clone();
            async move { client.put(k, format!("value of {k}"), Some(cl)).await }
        });
        for r in futures::future::join_all(writes).await {
            assert_eq!(r.status, 200, "{}", r.text());
        }
    }
}

#[tokio::test]
async fn scan_visits_every_key_once() {
    let c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..1_000).map(|i| format!("user:{i}")).collect();
    put_all(&c, &keys, "quorum").await;
    let deleted: HashSet<&String> = keys.iter().step_by(10).collect();
    let (deleter, reader) = (c.client(1), c.client(2));
    for k in &deleted {
        assert_eq!(deleter.delete(k, Some("quorum")).await.status, 200);
    }
    let client = c.client(0);
    let mut pages = 0;
    let mut records = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let r = client.get_path(&path(cursor.as_deref(), "limit=50")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let page = r.json();
        let got = page["records"].as_array().unwrap();
        assert!(got.len() <= 50, "a page holds {} records", got.len());
        records.extend(got.iter().cloned());
        pages += 1;
        match page["next"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => break,
        }
    }
    let found = keys_in_order(&records);
    assert_eq!(found.len(), 900, "{pages} pages");
    let live: HashSet<&String> = keys.iter().filter(|k| !deleted.contains(k)).collect();
    assert_eq!(found.iter().collect::<HashSet<_>>(), live);
    // Each record has the value and timestamp a read returns.
    for record in &records {
        let key = key_of(record);
        let read = reader.get(&key, Some("quorum")).await;
        assert_eq!(read.status, 200);
        assert_eq!(value_of(record), read.body, "{key}");
        assert_eq!(
            record["timestamp"].as_str(),
            read.timestamp.as_deref(),
            "{key}"
        );
        assert!(record.get("key_base64").is_none());
    }
    assert!(
        pages >= 18,
        "{pages} pages for 1,000 records at 50 per page"
    );
    println!("scanned 900 live keys of 1,000 in {pages} pages of at most 50");

    // Keys without values: the same keys, no value field.
    let (keys_only, _) = scan_all(&client, None, "values=false&limit=100").await;
    assert_eq!(keys_in_order(&keys_only), found);
    for record in &keys_only {
        assert!(record.get("value").is_none(), "{record}");
        assert!(record["timestamp"].is_string());
    }
    c.shutdown().await;
}

#[tokio::test]
async fn invalid_scan_parameters_are_refused() {
    let c = TestCluster::start(1).await;
    let client = c.client(0);
    let longest_key = "ab".repeat(1024);
    for query in [
        "cursor=xyz".to_string(),
        "cursor=".to_string(),
        "cursor=00A3F2C4E5B6D7E8".to_string(),
        "cursor=00a3f2c4e5b6d7e".to_string(),
        "cursor=00a3f2c4e5b6d7e8.".to_string(),
        "cursor=00a3f2c4e5b6d7e8.757".to_string(),
        format!("cursor=0000000000000000.{longest_key}ab"),
        "limit=0".to_string(),
        "limit=10001".to_string(),
        "limit=-1".to_string(),
        "limit=ten".to_string(),
        "consistency=two".to_string(),
        "values=maybe".to_string(),
    ] {
        let r = client.get_path(&format!("/v1/scan?{query}")).await;
        assert_eq!(r.status, 400, "{query}: {}", r.text());
        assert_eq!(r.error_code(), "invalid_request", "{query}");
    }
    for query in [
        "limit=1".to_string(),
        "limit=10000".to_string(),
        "consistency=all".to_string(),
        format!("cursor=0000000000000000.{longest_key}"),
        "cursor=ffffffffffffffff".to_string(),
    ] {
        let r = client.get_path(&format!("/v1/scan?{query}")).await;
        assert_eq!(r.status, 200, "{query}: {}", r.text());
    }
    c.shutdown().await;
}

#[tokio::test]
async fn keys_that_are_not_utf8_are_returned_in_base64() {
    let c = TestCluster::start(1).await;
    // Only possible by loading crafted records: API keys arrive in the URL path as UTF-8.
    c.node(0)
        .storage
        .put(Record::put(
            vec![0xff, b'k'],
            "binary key",
            Timestamp::new(5, 0, 1),
        ))
        .unwrap();
    assert_eq!(c.client(0).put("text", "v", None).await.status, 200);
    let (records, _) = scan_all(&c.client(0), None, "").await;
    assert_eq!(records.len(), 2);
    let binary = records
        .iter()
        .find(|r| r.get("key").is_none())
        .expect("a record without key");
    assert_eq!(binary["key_base64"], "/2s=");
    assert_eq!(value_of(binary), b"binary key");
    let text = records.iter().find(|r| r["key"] == "text").unwrap();
    assert!(text.get("key_base64").is_none());
    c.shutdown().await;
}

#[tokio::test]
async fn scan_at_all_returns_the_newest_version() {
    let c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..30).map(|i| format!("k{i}")).collect();
    put_all(&c, &keys, "all").await;
    // Node 1 alone gets newer versions of k0..k9 and deletes of k10..k19, as if the other
    // replicas had missed those writes.
    let newer = |k: &str| {
        let ts = c.local_record(1, k).unwrap().ts;
        Timestamp::new(ts.wall_ms + 1_000, 0, 7)
    };
    let mut records = Vec::new();
    for k in &keys[..10] {
        records.push(Record::put(k.as_str(), format!("newer {k}"), newer(k)));
    }
    for k in &keys[10..20] {
        records.push(Record::tombstone(k.as_str(), newer(k)));
    }
    c.node(1).storage.put_batch(records).unwrap();

    let (found, _) = scan_all(&c.client(0), None, "consistency=all&limit=7").await;
    let found: BTreeMap<String, Vec<u8>> = found.iter().map(|r| (key_of(r), value_of(r))).collect();
    let expected: BTreeMap<String, Vec<u8>> = keys[..10]
        .iter()
        .map(|k| (k.clone(), format!("newer {k}").into_bytes()))
        .chain(
            keys[20..]
                .iter()
                .map(|k| (k.clone(), format!("value of {k}").into_bytes())),
        )
        .collect();
    assert_eq!(found, expected);
    // Scans do not write: the other replicas still hold the older versions.
    assert_eq!(c.local_value(0, "k0").unwrap(), b"value of k0");
    assert_eq!(c.local_value(2, "k15").unwrap(), b"value of k15");
    c.shutdown().await;
}

#[tokio::test]
async fn short_replica_answer_hides_no_key() {
    // One ring position per node: a few large intervals, so one replica holds more than a
    // page's 4 MiB in a single interval and its answer is cut short.
    let c = TestCluster::start_with(3, |_, cfg| cfg.vnodes = 1).await;
    let ts = |wall: u64| Timestamp::new(wall, 0, 9);
    // Node 0 alone: 40 keys with 600 KiB values; node 1 deletes every second one, so the
    // merged page holds far fewer bytes than node 0's answer. Node 1 alone: 300 small keys.
    let big: Vec<String> = (0..40).map(|i| format!("big-{i}")).collect();
    let small: Vec<String> = (0..300).map(|i| format!("small-{i}")).collect();
    let mut on_0 = Vec::new();
    let mut on_1 = Vec::new();
    for (i, k) in big.iter().enumerate() {
        on_0.push(Record::put(k.as_str(), vec![b'x'; 600 * 1024], ts(1_000)));
        if i % 2 == 1 {
            on_1.push(Record::tombstone(k.as_str(), ts(2_000)));
        }
    }
    for k in &small {
        on_1.push(Record::put(k.as_str(), "small", ts(1_000)));
    }
    for chunk in on_0.chunks(8) {
        c.node(0).storage.put_batch(chunk.to_vec()).unwrap();
    }
    c.node(1).storage.put_batch(on_1).unwrap();

    let (found, pages) = scan_all(&c.client(2), None, "consistency=all&limit=10000").await;
    let found = keys_in_order(&found);
    // The big keys at even positions are live; the others were deleted on node 1.
    let mut expected: Vec<String> = big.iter().step_by(2).cloned().collect();
    expected.extend(small.iter().cloned());
    let found_set: HashSet<&String> = found.iter().collect();
    let expected_set: HashSet<&String> = expected.iter().collect();
    let missing: Vec<&&String> = expected_set.difference(&found_set).collect();
    assert!(missing.is_empty(), "missing {missing:?}");
    assert_eq!(found.len(), expected.len());
    // 20 live values of 600 KiB do not fit in fewer than 3 pages of about 4 MiB.
    assert!(pages >= 3, "{pages} pages");
    println!("{} keys in {pages} pages", found.len());
    c.shutdown().await;
}

#[tokio::test]
async fn scan_with_a_replica_down() {
    let mut c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..200).map(|i| format!("k{i}")).collect();
    put_all(&c, &keys, "all").await;
    let client = c.client(0);
    let first = client.get_path("/v1/scan?limit=50").await.json();
    let cursor = first["next"].as_str().unwrap().to_string();
    let first_keys: Vec<Value> = first["records"].as_array().unwrap().clone();

    c.crash(2).await;
    assert!(
        eventually(DEADLINE, || async {
            c.status_seen_by(0, 2).as_deref() == Some("down")
        })
        .await
    );
    let failed: Resp = client
        .get_path(&path(Some(&cursor), "limit=50&consistency=all"))
        .await;
    assert_eq!(failed.status, 503, "{}", failed.text());
    assert_eq!(failed.error_code(), "insufficient_replicas");
    let message = failed.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(message.starts_with("scan of tokens "), "{message}");
    let (at_quorum, _) = scan_all(&client, None, "limit=50&consistency=quorum").await;
    assert_eq!(keys_in_order(&at_quorum).len(), 200);

    c.restart(2).await;
    assert!(c.wait_converged(DEADLINE).await);
    let (rest, _) = scan_all(&client, Some(cursor), "limit=50&consistency=all").await;
    let mut all = first_keys;
    all.extend(rest);
    let found = keys_in_order(&all);
    assert_eq!(
        found.iter().collect::<HashSet<_>>(),
        keys.iter().collect::<HashSet<_>>()
    );
    c.shutdown().await;
}

#[tokio::test]
async fn scan_resumes_after_a_node_joins() {
    let mut c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..600).map(|i| format!("k{i}")).collect();
    put_all(&c, &keys, "all").await;
    let client = c.client(0);
    let mut records = Vec::new();
    let mut cursor = None;
    while records.len() < 300 {
        let page = client
            .get_path(&path(cursor.as_deref(), "limit=50"))
            .await
            .json();
        records.extend(page["records"].as_array().unwrap().iter().cloned());
        cursor = Some(page["next"].as_str().unwrap().to_string());
    }
    let new = c.add_node().await;
    let id = c.id(new);
    assert!(c.wait_converged(DEADLINE).await);
    assert!(
        eventually(DEADLINE, || async {
            (0..4).all(|i| c.node(i).membership.current_ring().contains(id))
        })
        .await,
        "the new node should own data on every node"
    );
    let owned = keys
        .iter()
        .filter(|k| c.replicas_of(k).contains(&new))
        .count();
    assert!(owned > 100, "the new node replicates {owned} keys");
    let (rest, _) = scan_all(&client, cursor, "limit=50").await;
    records.extend(rest);
    let found = keys_in_order(&records);
    assert_eq!(found.len(), 600);
    assert_eq!(
        found.iter().collect::<HashSet<_>>(),
        keys.iter().collect::<HashSet<_>>()
    );
    c.shutdown().await;
}
