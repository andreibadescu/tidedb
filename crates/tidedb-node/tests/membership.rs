//! Cluster membership: joining, gossip, failure detection and cluster status.

mod common;

use std::time::Duration;

use common::cluster::TestCluster;
use common::{Client, eventually, test_config};
use tidedb_node::{RunningNode, StartOptions};

const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::test]
async fn three_nodes_form_a_cluster() {
    let c = TestCluster::start(3).await;
    for (i, _) in c.running() {
        for j in 0..3 {
            assert_eq!(
                c.status_seen_by(i, j).as_deref(),
                Some("up"),
                "node {i} about node {j}"
            );
        }
    }
    c.shutdown().await;
}

#[tokio::test]
async fn members_are_discovered_indirectly_through_gossip() {
    let mut c = TestCluster::start(2).await;
    // C joins through B, and C cannot reach A: A can only learn about C from B.
    let b_addr = c.configs[1].peer_listen.clone();
    let a_addr = c.configs[0].peer_listen.clone();
    let mut cfg = c.new_config();
    cfg.seeds = vec![b_addr];
    let transport = std::sync::Arc::new(tidedb_node::transport::Transport::new());
    transport.block(&a_addr);
    let opts = StartOptions {
        transport: Some(transport),
        ..Default::default()
    };
    let mut node = RunningNode::start(cfg, opts).await.unwrap();
    node.wait_started().await.unwrap();
    let c_id = node.node_id;
    assert!(
        eventually(DEADLINE, || async {
            c.node(0)
                .membership
                .get(c_id)
                .is_some_and(|m| m.status_str() == "up")
        })
        .await,
        "A should learn about C through B"
    );
    node.shutdown().await.unwrap();
    c.shutdown().await;
}

#[tokio::test]
async fn mismatched_replication_factor_is_refused() {
    let mut c = TestCluster::start(1).await;
    let mut cfg = c.new_config();
    cfg.replication_factor = tidedb_node::ring::Replication::Each(2);
    let mut node = RunningNode::start(cfg, StartOptions::default())
        .await
        .unwrap();
    let err = node.wait_started().await.unwrap_err().to_string();
    assert!(
        err.contains("replication factor") && err.contains('3') && err.contains('2'),
        "{err}"
    );
    node.shutdown().await.unwrap();
    assert_eq!(
        c.node(0).membership.snapshot().len(),
        1,
        "the refused node is not a member"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn a_node_waits_for_an_unavailable_seed() {
    // Reserve the seed's addresses with bound sockets that do not listen yet: B's connections
    // are refused, and no other node (in this or a parallel test) can take the ports, as it
    // could if they were picked and released before A starts.
    let reserve = || {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_reuseaddr(true).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap().to_string();
        (socket, addr)
    };
    let ((client_socket, seed_client), (peer_socket, seed_peer)) = (reserve(), reserve());
    let dir_b = tempfile::tempdir().unwrap();
    let mut cfg_b = test_config(dir_b.path());
    cfg_b.seeds = vec![seed_peer.clone()];
    let node_b = RunningNode::start(cfg_b, StartOptions::default())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !node_b.is_ready(),
        "B must not be ready before it has joined"
    );

    let dir_a = tempfile::tempdir().unwrap();
    let mut cfg_a = test_config(dir_a.path());
    cfg_a.listen = seed_client;
    cfg_a.peer_listen = seed_peer.clone();
    cfg_a.seeds = vec![seed_peer];
    let opts_a = StartOptions {
        client_socket: Some(client_socket),
        peer_socket: Some(peer_socket),
        ..Default::default()
    };
    let mut node_a = RunningNode::start(cfg_a, opts_a).await.unwrap();
    node_a.wait_started().await.unwrap();
    assert!(
        eventually(DEADLINE, || async { node_b.is_ready() }).await,
        "B joins once the seed is up"
    );
    let (a, b) = (node_a.node().unwrap(), node_b.node().unwrap());
    assert!(
        eventually(DEADLINE, || async {
            a.membership
                .get(node_b.node_id)
                .is_some_and(|m| m.status_str() == "up")
                && b.membership
                    .get(node_a.node_id)
                    .is_some_and(|m| m.status_str() == "up")
        })
        .await
    );
    node_b.shutdown().await.unwrap();
    node_a.shutdown().await.unwrap();
}

#[tokio::test]
async fn crashed_peer_is_marked_down_and_up_again_after_restart() {
    let mut c = TestCluster::start(3).await;
    let c_id = c.id(2);
    c.crash(2).await;
    assert!(
        eventually(DEADLINE, || async {
            c.status_seen_by(0, 2).as_deref() == Some("down")
                && c.status_seen_by(1, 2).as_deref() == Some("down")
        })
        .await,
        "A and B should mark C down"
    );
    assert!(
        c.node(0).membership.current_ring().contains(c_id),
        "a down node keeps its ring positions"
    );
    let status = c.client(0).get_path("/v1/cluster").await.json();
    let member = status["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["node_id"] == c_id.to_string())
        .unwrap();
    assert_eq!(member["status"], "down");
    assert!(member["ring_share"].as_f64().unwrap() > 0.0);

    c.restart(2).await;
    assert!(
        c.wait_converged(DEADLINE).await,
        "C should be up again everywhere"
    );
    assert_eq!(c.id(2), c_id);
    c.shutdown().await;
}

#[tokio::test]
async fn restart_with_a_new_address_is_picked_up() {
    let mut c = TestCluster::start(3).await;
    c.stop(2).await;
    let old = c.configs[2].peer_listen.clone();
    c.restart_with(2, |cfg| {
        cfg.listen = "127.0.0.1:0".into();
        cfg.peer_listen = "127.0.0.1:0".into();
    })
    .await;
    let new = c.configs[2].peer_listen.clone();
    assert_ne!(old, new);
    let id = c.id(2);
    assert!(
        eventually(DEADLINE, || async {
            [0, 1]
                .iter()
                .all(|&o| c.node(o).membership.peer_addr(id).as_deref() == Some(new.as_str()))
        })
        .await,
        "peers should use C's new address"
    );
    assert!(c.wait_converged(DEADLINE).await);
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_status_lists_all_members_with_shares_adding_up_to_100() {
    let c = TestCluster::start(3).await;
    for cfg in &c.configs {
        let status = Client::new(&cfg.listen)
            .get_path("/v1/cluster")
            .await
            .json();
        assert_eq!(status["replication_factor"], 3);
        let members = status["members"].as_array().unwrap();
        assert_eq!(members.len(), 3);
        assert!(
            members
                .iter()
                .all(|m| m["status"] == "up" && m["positions"] == 128)
        );
        let total: f64 = members
            .iter()
            .map(|m| m["ring_share"].as_f64().unwrap())
            .sum();
        assert!((total - 100.0).abs() < 0.01, "{total}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn peer_api_round_trip_and_errors() {
    use tidedb_node::protocol::{GOSSIP, GossipMsg, GossipReply};
    use tidedb_node::transport::{PeerError, Transport};
    let c = TestCluster::start(1).await;
    let t = Transport::new();
    let addr = c.configs[0].peer_listen.clone();
    let timeout = Duration::from_secs(1);
    let ok: GossipReply = t
        .call(
            &addr,
            GOSSIP,
            &GossipMsg::new("tidedb".into(), vec![]),
            timeout,
        )
        .await
        .unwrap();
    assert_eq!(ok.members.len(), 1);
    assert_eq!(ok.members[0].id, c.id(0));
    let wrong = t
        .call::<_, GossipReply>(
            &addr,
            GOSSIP,
            &GossipMsg::new("other".into(), vec![]),
            timeout,
        )
        .await;
    assert!(
        matches!(&wrong, Err(PeerError::Remote(_, m)) if m.contains("cluster name mismatch")),
        "{wrong:?}"
    );
    t.block(&addr);
    let blocked = t
        .call::<_, GossipReply>(
            &addr,
            GOSSIP,
            &GossipMsg::new("tidedb".into(), vec![]),
            timeout,
        )
        .await;
    assert!(matches!(blocked, Err(PeerError::Unreachable(..))));
    c.shutdown().await;
}

#[tokio::test]
async fn restarted_seed_keeps_its_view() {
    let mut c = TestCluster::start(3).await;
    let seed_dir = c.node(0).data_dir.clone();
    assert!(
        eventually(DEADLINE, || async {
            tidedb_node::known_members::load(&seed_dir).is_ok_and(|m| {
                m.len() == 3
                    && m.iter()
                        .all(|s| s.status == tidedb_node::membership::Status::Up)
            })
        })
        .await,
        "the seed stores the three members as up"
    );
    // Nodes 1 and 2 stop calling the seed, so after its restart it can learn nothing from them:
    // it is its own and only seed, and has only what it stored.
    let seed_addr = c.node(0).peer_addr.clone();
    for i in [1, 2] {
        c.node(i).transport.block(&seed_addr);
    }
    c.crash(0).await;
    c.restart(0).await;
    assert_eq!(
        c.node(0).membership.current_ring().nodes().len(),
        3,
        "the restarted seed has its three-node ring as soon as it is ready"
    );
    let ring = c.node(1).membership.current_ring();
    for n in 0..100 {
        let key = format!("after-restart-{n}");
        let r = c.client(0).put(&key, "v", Some("quorum")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let holding = ring
            .replicas_for_key(key.as_bytes())
            .into_iter()
            .filter(|id| c.local_value(c.index_of(*id), &key).is_some())
            .count();
        assert!(holding >= 2, "{key} is on {holding} of its 3 replicas");
    }
    c.heal();
    c.shutdown().await;
}

#[tokio::test]
async fn a_damaged_member_file_is_ignored() {
    let mut c = TestCluster::start(3).await;
    c.stop(1).await;
    let dir = c.configs[1].data_dir.clone();
    std::fs::write(tidedb_node::known_members::path(&dir), "{\"members\": [").unwrap();
    c.restart(1).await;
    assert!(
        c.wait_converged(DEADLINE).await,
        "node 1 joins as without the file"
    );
    assert!(
        eventually(DEADLINE, || async {
            tidedb_node::known_members::load(&dir).is_ok_and(|m| m.len() == 3)
        })
        .await,
        "the file is written again"
    );
    c.shutdown().await;
}
