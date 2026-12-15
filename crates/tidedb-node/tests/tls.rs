//! TLS: HTTPS on the client API and mutual TLS between nodes.

mod common;

use std::time::Duration;

use common::certs::TestCa;
use common::cluster::TestCluster;
use common::{Client, eventually, sample, test_config};
use tidedb_node::config::TlsMode;
use tidedb_node::protocol::{GOSSIP, GossipMsg, GossipReply};
use tidedb_node::tls::NodeTls;
use tidedb_node::transport::{PeerError, Transport};
use tidedb_node::{Config, RunningNode, StartOptions};

const DEADLINE: Duration = Duration::from_secs(10);

async fn start(config: Config) -> RunningNode {
    let mut node = RunningNode::start(config, StartOptions::default())
        .await
        .unwrap();
    node.wait_started().await.unwrap();
    node
}

/// A started single node with `mode` and a certificate from `ca` for 127.0.0.1.
async fn start_tls(ca: &TestCa, mode: TlsMode, name: &str) -> (RunningNode, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    ca.configure(&mut config, mode, name);
    (start(config).await, dir)
}

fn failures(node: &RunningNode, api: &str) -> u64 {
    node.shared().metrics.tls_handshake_failures.get(&[api])
}

/// A peer client with a certificate from `ca`, the way a node in that cluster calls its peers.
fn peer_transport(ca: &TestCa, name: &str) -> Transport {
    let mut config = Config::with_data_dir("/unused");
    ca.configure(&mut config, TlsMode::Peer, name);
    Transport::with_tls(NodeTls::load(&config).unwrap().peer_client)
}

async fn gossip(t: &Transport, addr: &str) -> Result<GossipReply, PeerError> {
    let msg = GossipMsg {
        cluster: "tidedb".into(),
        members: vec![],
    };
    t.call(addr, GOSSIP, &msg, Duration::from_secs(2)).await
}

#[tokio::test]
async fn plain_http_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let node = start(test_config(dir.path())).await;
    let client = Client::new(node.client_addr);
    assert_eq!(client.put("k", "v", None).await.status, 200);
    assert_eq!(client.get("k", None).await.body, b"v");
    let reply = gossip(&Transport::new(), &node.peer_addr.to_string()).await;
    assert_eq!(reply.unwrap().members.len(), 1);
    let scrape = client.get_path("/metrics").await.text();
    assert!(
        !scrape.contains("tidedb_tls_handshake_failures_total{"),
        "{scrape}"
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_api_over_https_with_the_cluster_ca() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::Client, "n0").await;
    let client = Client::https(node.client_addr, &ca.ca);
    let r = client.put("secret", "value", None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = client.get("secret", None).await;
    assert_eq!((r.status, r.body.as_slice()), (200, b"value".as_slice()));
    // The peer API stays plain with --tls client.
    assert!(
        gossip(&Transport::new(), &node.peer_addr.to_string())
            .await
            .is_ok()
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn plain_http_to_a_tls_port_gets_no_response_and_is_counted() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::Client, "n0").await;
    let https = Client::https(node.client_addr, &ca.ca);
    let before = sample(
        &https.get_path("/metrics").await.text(),
        "tidedb_tls_handshake_failures_total{api=\"client\"}",
    );
    assert_eq!(before, Some(0.0));
    let plain = Client::new(node.client_addr)
        .get_path_result("/health/ready")
        .await;
    assert!(plain.is_err(), "plain HTTP got a response");
    assert!(
        eventually(DEADLINE, || async {
            let scrape = https.get_path("/metrics").await.text();
            sample(
                &scrape,
                "tidedb_tls_handshake_failures_total{api=\"client\"}",
            ) == Some(1.0)
        })
        .await,
        "the failed handshake was not counted"
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_that_does_not_trust_the_ca_rejects_the_server() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::Client, "n0").await;
    let other = TestCa::new();
    let err = Client::https(node.client_addr, &other.ca)
        .get_path_result("/health/ready")
        .await
        .err()
        .expect("an untrusted certificate was accepted");
    assert!(err.to_lowercase().contains("certificate"), "{err}");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn tls_cluster_forms_and_replicates() {
    let ca = TestCa::new();
    let c = TestCluster::start_with(3, |i, config| {
        ca.configure(config, TlsMode::All, &format!("n{i}"))
    })
    .await;
    let r = Client::https(&c.configs[0].listen, &ca.ca)
        .put("replicated", "everywhere", Some("quorum"))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = Client::https(&c.configs[2].listen, &ca.ca)
        .get("replicated", Some("all"))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body, b"everywhere");
    c.shutdown().await;
}

#[tokio::test]
async fn node_with_a_certificate_from_another_ca_cannot_join() {
    let ca = TestCa::new();
    let c = TestCluster::start_with(2, |i, config| {
        ca.configure(config, TlsMode::All, &format!("n{i}"))
    })
    .await;
    let foreign = TestCa::new();
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    foreign.configure(&mut config, TlsMode::All, "intruder");
    config.seeds = vec![c.seed()];
    let intruder = RunningNode::start(config, StartOptions::default())
        .await
        .unwrap();
    let cluster_failures = || c.running().map(|(_, n)| failures(n, "peer")).sum::<u64>();
    // Several join attempts (one every 100 ms), each refused during the handshake.
    assert!(
        eventually(DEADLINE, || async { cluster_failures() >= 5 }).await,
        "the cluster did not count failed peer handshakes"
    );
    assert!(!intruder.is_ready());
    for (i, _) in c.running() {
        assert!(c.node(i).membership.get(intruder.node_id).is_none());
    }
    assert!(c.converged());
    intruder.shutdown().await.unwrap();
    c.shutdown().await;
}

#[tokio::test]
async fn peer_api_refuses_a_client_without_a_certificate() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::Peer, "n0").await;
    let peer = node.peer_addr.to_string();
    // Trusts the CA, so only the missing client certificate is wrong.
    let result = Client::https(&peer, &ca.ca).get_path_result("/").await;
    assert!(
        result.is_err(),
        "a client without a certificate got a response"
    );
    assert!(
        eventually(DEADLINE, || async { failures(&node, "peer") >= 1 }).await,
        "the refused handshake was not counted"
    );
    // The same call with a cluster certificate works.
    assert!(gossip(&peer_transport(&ca, "caller"), &peer).await.is_ok());
    // The client API stays plain with --tls peer.
    assert_eq!(
        Client::new(node.client_addr)
            .get_path("/health/ready")
            .await
            .status,
        200
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn peer_certificate_must_name_the_dialled_address() {
    let ca = TestCa::new();
    let (named, _d1) = start_tls(&ca, TlsMode::Peer, "named").await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config(dir.path());
    ca.configure(&mut config, TlsMode::Peer, "misnamed");
    let (cert, key) = ca.node("misnamed", &["elsewhere.invalid"]);
    config.tls_cert = Some(cert);
    config.tls_key = Some(key);
    let misnamed = start(config).await;

    let t = peer_transport(&ca, "caller");
    assert!(gossip(&t, &named.peer_addr.to_string()).await.is_ok());
    let err = gossip(&t, &misnamed.peer_addr.to_string()).await;
    assert!(
        matches!(&err, Err(PeerError::Unreachable(_, m)) if m.contains("not valid for name")),
        "{err:?}"
    );
    assert!(
        eventually(DEADLINE, || async { failures(&misnamed, "peer") >= 1 }).await,
        "the misnamed peer did not see a failed handshake"
    );
    named.shutdown().await.unwrap();
    misnamed.shutdown().await.unwrap();
}

#[tokio::test]
async fn tls_metrics_are_exported_for_both_apis() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::All, "n0").await;
    let scrape = Client::https(node.client_addr, &ca.ca)
        .get_path("/metrics")
        .await
        .text();
    for api in ["client", "peer"] {
        let series = format!("tidedb_tls_handshake_failures_total{{api=\"{api}\"}}");
        assert_eq!(sample(&scrape, &series), Some(0.0), "{scrape}");
    }
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_silent_client_does_not_block_others_and_its_handshake_times_out() {
    let ca = TestCa::new();
    let (node, _dir) = start_tls(&ca, TlsMode::Client, "n0").await;
    // Connects and never starts the handshake.
    let silent = tokio::net::TcpStream::connect(node.client_addr)
        .await
        .unwrap();
    let r = Client::https(node.client_addr, &ca.ca)
        .get_path("/health/ready")
        .await;
    assert_eq!(
        r.status, 200,
        "the accept loop waited for the silent client"
    );
    assert_eq!(failures(&node, "client"), 0);
    let limit = tidedb_node::tls::HANDSHAKE_TIMEOUT + Duration::from_secs(5);
    assert!(
        eventually(limit, || async { failures(&node, "client") == 1 }).await,
        "the silent handshake was not timed out and counted"
    );
    drop(silent);
    node.shutdown().await.unwrap();
}
