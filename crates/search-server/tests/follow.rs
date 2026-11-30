//! Follower indices on nodes sharing one object store (cross-cluster replication, slice 1a:
//! docs/search/cross-cluster-replication.md section 8). A follower names its leader's segments
//! and replays its WAL tail; these tests check what clients see of that: the follower's
//! documents are the leader's (`_id`, `_seq_no`, `_version`, `_source`) through writes, flushes,
//! a leader takeover, a follower takeover and a deleted leader index, and a paused follower keeps
//! what it served.
//!
//! Nothing waits on time: the follow task's poll is set to an hour, and each test asks a
//! follower to look at its leader when it wants it to (`ClusterData::follow_settle`).

#![recursion_limit = "256"]

mod common;

use async_trait::async_trait;
use base64::Engine;
use search_es::remote::links::{FollowCheck, Links};
use search_es::xpack::ccr::{FollowGrants, Grant};
use search_es::{EsError, EsRequest, EsResponse, EsResult};
use search_server::lease::{Leases, MemoryLeases};
use search_server::node::OWNER_HEADER;
use search_server::persist::FollowConfig;
use search_server::{ClusterSpec, Node, NodeConfig, ObjectStores, StaticCatalog};
use search_store::{FollowState, ShardId, Store};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// What a control plane does for links and grants, in memory: every node of a test shares one.
#[derive(Default)]
struct World {
    nodes: Mutex<Vec<Weak<Node>>>,
    /// The cross-cluster key a cluster's remotes present, by target: `(id, secret)`.
    keys: Mutex<HashMap<String, (String, String)>>,
    grants: Mutex<HashMap<String, Vec<Grant>>>,
}

impl World {
    fn nodes(&self) -> Vec<Arc<Node>> {
        self.nodes.lock().unwrap().iter().filter_map(Weak::upgrade).collect()
    }

    /// Runs `req` on whichever node owns its cluster.
    async fn on_owner(&self, req: EsRequest) -> EsResponse {
        let nodes = self.nodes();
        let mut last = None;
        for n in &nodes {
            let r = n.handle(req.clone()).await;
            if !r.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(OWNER_HEADER)) {
                return r;
            }
            last = Some(r);
        }
        last.expect("a node")
    }
}

#[async_trait]
impl Links for World {
    fn target(&self, address: &str) -> Option<String> {
        matches!(address, "lead" | "foll").then(|| address.to_string())
    }
    async fn may_link(&self, _local: &str, _target: &str) -> bool {
        true
    }
    async fn has_credentials(&self, _local: &str, _alias: &str) -> bool {
        true
    }
    async fn send(&self, _local: &str, _alias: &str, target: &str, mut req: EsRequest) -> Result<EsResponse, EsError> {
        let Some((id, secret)) = self.keys.lock().unwrap().get(target).cloned() else { return Err(EsError::new(500, "connect_transport_exception", "no key")) };
        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{id}@{target}:{secret}"));
        req.headers.push(("Authorization".into(), format!("ApiKey {token}")));
        Ok(self.on_owner(req).await)
    }
    async fn follow_check(&self, local: &str, _alias: &str, leader: &str, index_uuid: &str) -> FollowCheck {
        let granted = self.grants.lock().unwrap().get(leader).is_some_and(|g| g.iter().any(|g| g.follower == local && g.index_uuid == index_uuid));
        if granted { FollowCheck::Granted { leader: leader.to_string() } } else { FollowCheck::Denied("the leader revoked the follower's access".into()) }
    }
}

#[async_trait]
impl FollowGrants for World {
    async fn grant(&self, leader: &str, grant: Grant) -> EsResult<()> {
        let mut g = self.grants.lock().unwrap();
        let of = g.entry(leader.to_string()).or_default();
        of.retain(|x| !(x.follower == grant.follower && x.index_uuid == grant.index_uuid));
        of.push(grant);
        Ok(())
    }
    async fn load(&self, _leader: &str) -> EsResult<()> {
        Ok(())
    }
    fn held(&self, leader: &str) -> Vec<Grant> {
        self.grants.lock().unwrap().get(leader).cloned().unwrap_or_default()
    }
    async fn revoke(&self, leader: &str, grants: &[Grant]) -> EsResult<()> {
        if let Some(of) = self.grants.lock().unwrap().get_mut(leader) {
            of.retain(|g| !grants.contains(g));
        }
        Ok(())
    }
}

fn cache_dir(tag: &str) -> std::path::PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    search_store::test_dir().join(format!("server-follow-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// A fleet node on `objects`: acknowledgements wait for object storage, clusters are owned
/// through `leases`.
async fn node(objects: &search_store::Objects, id: &str, world: &Arc<World>, leases: &Arc<MemoryLeases>) -> (Arc<Node>, Store) {
    let mut cfg = search_store::StoreConfig { node: id.to_string(), ..Default::default() };
    cfg.wal.sync_objects = true;
    cfg.wal.ship_interval = Duration::from_millis(20);
    let store = Store::open(objects.clone(), cache_dir(id), cfg).await.unwrap();
    let catalog = Arc::new(StaticCatalog::new());
    for c in ["lead", "foll"] {
        catalog.insert(ClusterSpec::new(c).with_password("pw"));
    }
    let n = Node::new(
        catalog,
        Arc::new(ObjectStores::new(store.clone())),
        NodeConfig {
            node_name: id.into(),
            links: Some(world.clone()),
            follow_grants: Some(world.clone()),
            // The tests say when a follower looks at its leader.
            follow: FollowConfig { poll: Duration::from_secs(3600), checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, ..FollowConfig::default() },
            ..NodeConfig::default()
        },
    );
    let leases: Arc<dyn Leases> = leases.clone();
    n.set_leases(leases);
    world.nodes.lock().unwrap().push(Arc::downgrade(&n));
    (n, store)
}

async fn call(n: &Arc<Node>, cluster: &str, method: &str, uri: &str, body: Value) -> (u16, Value) {
    let raw = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
    let mut r = EsRequest::json(method, uri, raw);
    r.headers.push(("authorization".into(), common::basic(cluster, "pw")));
    if std::env::var_os("FOLLOW_TEST_TRACE").is_some() {
        eprintln!("-> {cluster} {method} {uri}");
    }
    // (Boxed: the node's request future is large, and every caller would hold one inline.)
    let resp = Box::pin(n.handle(r)).await;
    (resp.status, serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
}

async fn ok(n: &Arc<Node>, cluster: &str, method: &str, uri: &str, body: Value) -> Value {
    let (status, v) = call(n, cluster, method, uri, body).await;
    assert!(status < 300, "{method} {uri} on {cluster}: {status} {v}");
    v
}

/// Every document of `index`: `_id` to (`_seq_no`, `_version`, `_source`).
async fn docs(n: &Arc<Node>, cluster: &str, index: &str) -> BTreeMap<String, (i64, i64, String)> {
    let v = ok(n, cluster, "POST", &format!("/{index}/_search?size=1000&seq_no_primary_term=true&version=true"), json!({ "query": { "match_all": {} } })).await;
    v["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["_id"].as_str().unwrap().to_string(), (h["_seq_no"].as_i64().unwrap(), h["_version"].as_i64().unwrap(), h["_source"].to_string())))
        .collect()
}

/// The leader cluster with a cross-cluster key that replicates `logs*`, and the follower
/// cluster with the leader as its remote `leader`.
async fn link(world: &World, leader: &Arc<Node>, follower: &Arc<Node>) {
    let key = ok(leader, "lead", "POST", "/_security/cross_cluster/api_key", json!({ "name": "ccr", "access": { "replication": [{ "names": ["logs*"] }] } })).await;
    world.keys.lock().unwrap().insert("lead".into(), (key["id"].as_str().unwrap().to_string(), key["api_key"].as_str().unwrap().to_string()));
    ok(follower, "foll", "PUT", "/_cluster/settings", json!({ "persistent": { "cluster.remote.leader.mode": "proxy", "cluster.remote.leader.proxy_address": "lead" } })).await;
}

async fn index(n: &Arc<Node>, id: &str, doc: Value) {
    ok(n, "lead", "PUT", &format!("/logs/_doc/{id}?refresh=true"), doc).await;
}

/// The follower looks at its leader now.
async fn settle(n: &Arc<Node>) {
    let l = n.get_loaded("foll").expect("the follower is loaded here");
    l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await.unwrap();
}

async fn follower_uuid(n: &Arc<Node>) -> String {
    let v = ok(n, "foll", "GET", "/logs-copy/_settings", Value::Null).await;
    v["logs-copy"]["settings"]["index"]["uuid"].as_str().unwrap().to_string()
}

/// One node, both clusters: follow, read-only, a mapping change, a leader flush (a rebase), a
/// close and reopen, pause, an unload and a load of the paused follower, unfollow. (In stages,
/// each a function of its own: a debug build gives every temporary of one long test body its
/// own stack slot.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_serves_its_leaders_documents_and_keeps_them_when_paused() {
    let objects = search_store::test_objects("server-follow");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 2, "number_of_replicas": 0 }, "mappings": { "properties": { "n": { "type": "integer" } } } })).await;
    for i in 0..6 {
        index(&n, &format!("d{i}"), json!({ "n": i })).await;
    }
    link(&world, &n, &n).await;
    Box::pin(refused_follows(&n)).await;
    Box::pin(follows_read_only(&n)).await;
    Box::pin(follows_changes_and_flushes(&n, &store)).await;
    let before_pause = Box::pin(closes_and_reopens(&n, &store)).await;
    Box::pin(pauses_and_reloads(&n, &store, &before_pause)).await;
    Box::pin(unfollows(&n, &before_pause)).await;
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// An unknown alias, a missing leader, an index the key doesn't replicate.
async fn refused_follows(n: &Arc<Node>) {
    let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "nope", "leader_index": "logs" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (404, Some("no_such_remote_cluster_exception")), "{v}");
    let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "missing" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (404, Some("index_not_found_exception")), "{v}");
    ok(n, "lead", "PUT", "/other", Value::Null).await;
    let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "other" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (403, Some("security_exception")), "the key's replication access doesn't name it: {v}");
}

async fn follows_read_only(n: &Arc<Node>) {
    let v = ok(n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs", "max_retry_delay": "1s" })).await;
    assert_eq!(v, json!({ "follow_index_created": true, "follow_index_shards_acked": true, "index_following_started": true }));
    let (status, v) = call(n, "foll", "PUT", "/logs-copy/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (500, Some("snapshot_restore_exception")), "{v}");
    assert_eq!(docs(n, "foll", "logs-copy").await, docs(n, "lead", "logs").await);
    assert_eq!(docs(n, "foll", "logs-copy").await.len(), 6);
    let info = ok(n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!(info["follower_indices"][0]["status"], "active");
    assert_eq!(info["follower_indices"][0]["parameters"]["max_retry_delay"], "1s", "tuning fields are echoed");
    assert_eq!(info["follower_indices"][0]["parameters"]["max_read_request_operation_count"], 5120);
    let settings = ok(n, "foll", "GET", "/logs-copy/_settings?flat_settings=true", Value::Null).await;
    assert_eq!(settings["logs-copy"]["settings"]["index.xpack.ccr.following_index"], "true");
    // Read-only, by the record (not a block a tenant could clear).
    let (status, v) = call(n, "foll", "PUT", "/logs-copy/_doc/x", json!({ "n": 1 })).await;
    assert_eq!((status, v["error"]["reason"].as_str()), (403, Some("a following engine does not accept operations without an assigned sequence number")));
    let (status, _) = call(n, "foll", "PUT", "/logs-copy/_mapping", json!({ "properties": { "extra": { "type": "keyword" } } })).await;
    assert_eq!(status, 403);
    let (status, _) = call(n, "foll", "POST", "/_aliases", json!({ "actions": [{ "add": { "index": "logs-copy", "alias": "a" } }] })).await;
    assert_eq!(status, 403);
}

/// The leader goes on (an update, a delete, a field its mapping didn't have), then flushes: a
/// new commit point, which the follower rebases on.
async fn follows_changes_and_flushes(n: &Arc<Node>, store: &Store) {
    index(n, "d1", json!({ "n": 100 })).await;
    ok(n, "lead", "DELETE", "/logs/_doc/d2?refresh=true", Value::Null).await;
    index(n, "d7", json!({ "n": 7, "note": "a new field" })).await;
    settle(n).await;
    assert_eq!(docs(n, "foll", "logs-copy").await, docs(n, "lead", "logs").await);
    let mapping = ok(n, "foll", "GET", "/logs-copy/_mapping", Value::Null).await;
    assert_eq!(mapping["logs-copy"]["mappings"]["properties"]["note"]["type"], "text", "the leader's mapping came before its operation: {mapping}");
    ok(n, "lead", "POST", "/logs/_flush", Value::Null).await;
    index(n, "d8", json!({ "n": 8 })).await;
    settle(n).await;
    assert_eq!(docs(n, "foll", "logs-copy").await, docs(n, "lead", "logs").await);
    // A `_flush` on the follower commits nothing of its own (its segments are the leader's).
    ok(n, "foll", "POST", "/logs-copy/_flush", Value::Null).await;
    let uuid = follower_uuid(n).await;
    for shard in 0..2 {
        let m = store.read_manifest("foll", &ShardId::new(uuid.clone(), shard)).await.unwrap().unwrap();
        let f = m.follow.as_ref().unwrap();
        assert_eq!((f.state, f.leader.as_str()), (FollowState::Following, "lead"));
        assert!(m.wal.iter().all(|w| w.cluster == "lead"), "the follower names only its leader's ranges while it follows: {:?}", m.wal);
    }
}

/// Closed while it follows: a close is a stop (what it applied goes into its own segments), and
/// it stays `active`, as on Elasticsearch. Reopened, it rebases and follows again. Returns the
/// leader's documents then.
async fn closes_and_reopens(n: &Arc<Node>, store: &Store) -> BTreeMap<String, (i64, i64, String)> {
    let uuid = follower_uuid(n).await;
    ok(n, "foll", "POST", "/logs-copy/_close", Value::Null).await;
    assert_eq!(ok(n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await["follower_indices"][0]["status"], "active");
    for shard in 0..2 {
        let m = store.read_manifest("foll", &ShardId::new(uuid.clone(), shard)).await.unwrap().unwrap();
        assert!(m.wal.is_empty(), "a closed follower holds none of its leader's WAL: {:?}", m.wal);
    }
    index(n, "d8b", json!({ "n": 80 })).await;
    ok(n, "foll", "POST", "/logs-copy/_open", Value::Null).await;
    settle(n).await;
    let leader = docs(n, "lead", "logs").await;
    assert_eq!(docs(n, "foll", "logs-copy").await, leader);
    leader
}

/// Pause: what it applied goes into segments of its own, and it lets go of the leader's WAL.
/// Unloaded and loaded again, it answers as before the pause.
async fn pauses_and_reloads(n: &Arc<Node>, store: &Store, before_pause: &BTreeMap<String, (i64, i64, String)>) {
    let uuid = follower_uuid(n).await;
    assert_eq!(ok(n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await, json!({ "acknowledged": true }));
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await;
    assert_eq!((status, v["error"]["reason"].as_str()), (400, Some("no shard follow tasks for [logs-copy]")));
    let info = ok(n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!(info["follower_indices"][0], json!({ "follower_index": "logs-copy", "remote_cluster": "leader", "leader_index": "logs", "status": "paused" }));
    index(n, "d9", json!({ "n": 9 })).await;
    settle(n).await;
    assert_eq!(&docs(n, "foll", "logs-copy").await, before_pause, "a paused follower reads nothing new");
    for shard in 0..2 {
        let m = store.read_manifest("foll", &ShardId::new(uuid.clone(), shard)).await.unwrap().unwrap();
        assert!(m.wal.is_empty(), "no leader range in a paused follower's commit point: {:?}", m.wal);
        assert_eq!(m.follow.as_ref().unwrap().state, FollowState::Stopped);
    }
    assert!(n.unload("foll").await);
    assert_eq!(&docs(n, "foll", "logs-copy").await, before_pause);
    let (status, _) = call(n, "foll", "PUT", "/logs-copy/_doc/x", json!({ "n": 1 })).await;
    assert_eq!(status, 403, "still a follower index");
}

/// Unfollow: paused, then closed. Reopened, it takes writes, and is an ordinary index.
async fn unfollows(n: &Arc<Node>, before_pause: &BTreeMap<String, (i64, i64, String)>) {
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_ccr/unfollow", Value::Null).await;
    assert_eq!((status, v["error"]["reason"].as_str()), (400, Some("cannot convert the follower index [logs-copy] to a non-follower, because it has not been closed")));
    ok(n, "foll", "POST", "/logs-copy/_close", Value::Null).await;
    assert_eq!(ok(n, "foll", "POST", "/logs-copy/_ccr/unfollow", Value::Null).await, json!({ "acknowledged": true }));
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_ccr/unfollow", Value::Null).await;
    assert_eq!((status, v["error"]["reason"].as_str()), (400, Some("index [logs-copy] is not a follower index")));
    ok(n, "foll", "POST", "/logs-copy/_open", Value::Null).await;
    ok(n, "foll", "PUT", "/logs-copy/_doc/own?refresh=true", json!({ "n": -1 })).await;
    let mut expected = before_pause.clone();
    let own = docs(n, "foll", "logs-copy").await;
    expected.insert("own".into(), own["own"].clone());
    assert_eq!(own, expected, "everything it served, and its own write");
    assert_eq!(ok(n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await, json!({ "follower_indices": [] }));
    assert!(n.unload("foll").await);
    assert_eq!(docs(n, "foll", "logs-copy").await, expected);
}

/// The leader moves to another node with operations nobody flushed, then the follower does:
/// each time the follower ends with exactly its leader's documents, no duplicate and no gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn following_survives_a_leader_takeover_and_a_follower_takeover() {
    let objects = search_store::test_objects("server-follow-takeover");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n1, store1) = node(&objects, "n1", &world, &leases).await;
    let (n2, _store2) = node(&objects, "n2", &world, &leases).await;
    // The leader on n1, the follower on n2.
    ok(&n1, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    for i in 0..4 {
        index(&n1, &format!("d{i}"), json!({ "n": i })).await;
    }
    link(&world, &n1, &n2).await;
    ok(&n2, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!(docs(&n2, "foll", "logs-copy").await.len(), 4);
    // More operations the follower hasn't read, and the leader's owner is gone without a flush.
    for i in 4..7 {
        index(&n1, &format!("d{i}"), json!({ "n": i })).await;
    }
    assert!(n1.force_unload("lead").await);
    // n2 takes the leader over: a new tenure, which says what it adopted and freezes what it
    // replayed, because the cluster is followed.
    index(&n2, "d7", json!({ "n": 7 })).await;
    settle(&n2).await;
    let leader = docs(&n2, "lead", "logs").await;
    assert_eq!(leader.len(), 8);
    assert_eq!(docs(&n2, "foll", "logs-copy").await, leader, "the old tenure to its freeze, then the new one");

    // The follower's owner goes without a word; n1 continues from the follower's commit point.
    index(&n2, "d8", json!({ "n": 8 })).await;
    let uuid = follower_uuid(&n2).await;
    assert!(n2.force_unload("foll").await);
    let leader = docs(&n2, "lead", "logs").await;
    assert_eq!(docs(&n1, "foll", "logs-copy").await, leader, "caught up at its load, before it served");
    index(&n2, "d9", json!({ "n": 9 })).await;
    settle(&n1).await;
    assert_eq!(docs(&n1, "foll", "logs-copy").await, docs(&n2, "lead", "logs").await);
    // The follower's commit points are fenced like any other: a node that still believes in
    // the follower's first tenure has its next write refused.
    let s = ShardId::new(uuid, 0);
    let m = store1.read_manifest("foll", &s).await.unwrap().unwrap();
    assert!(m.follow.is_some());
    let stale = Store::open(objects.clone(), cache_dir("stale"), search_store::StoreConfig { node: "n3".into(), ..Default::default() }).await.unwrap();
    stale.set_epoch("foll", 1);
    let err = stale.write_follow_manifest("foll", &s, &m).await.unwrap_err();
    assert!(err.downcast_ref::<search_store::Fenced>().is_some(), "{err:#}");
    stale.close().await.unwrap();
    n1.shutdown(Duration::from_secs(30)).await.unwrap();
    n2.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// The leader index is deleted with acknowledged operations the follower hadn't read yet: the
/// follower finishes its leader's range before it flushes, so it keeps every one of them, stays
/// readable and read-only, and holds nothing of the leader's WAL afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_of_a_deleted_leader_index_keeps_every_acknowledged_document() {
    let objects = search_store::test_objects("server-follow-deleted");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    for i in 0..3 {
        index(&n, &format!("d{i}"), json!({ "n": i })).await;
    }
    link(&world, &n, &n).await;
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    // Acknowledged on the leader, not yet read by the follower.
    for i in 3..6 {
        index(&n, &format!("d{i}"), json!({ "n": i })).await;
    }
    let acknowledged = docs(&n, "lead", "logs").await;
    assert_eq!(acknowledged.len(), 6);
    ok(&n, "lead", "DELETE", "/logs", Value::Null).await;
    settle(&n).await;
    assert_eq!(docs(&n, "foll", "logs-copy").await, acknowledged);
    // As on Elasticsearch: still `active` in info, still read-only.
    let info = ok(&n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!(info["follower_indices"][0]["status"], "active");
    let (status, _) = call(&n, "foll", "PUT", "/logs-copy/_doc/x", json!({ "n": 1 })).await;
    assert_eq!(status, 403);
    let uuid = follower_uuid(&n).await;
    let m = store.read_manifest("foll", &ShardId::new(uuid, 0)).await.unwrap().unwrap();
    assert!(m.wal.is_empty() && m.follow.as_ref().unwrap().state == FollowState::Stopped, "its tail is in its own segments: {m:?}");
    // And it survives a reload from those segments alone.
    assert!(n.unload("foll").await);
    assert_eq!(docs(&n, "foll", "logs-copy").await, acknowledged);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}
