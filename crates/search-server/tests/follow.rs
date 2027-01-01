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
    /// How many more `follow_check`s are granted before the leader's answer is a denial.
    checks_left: Mutex<Option<u32>>,
    /// What happens in the store when a follower asks its leader's owner for its adoption
    /// record: in the middle of a look, after its first listings and before its reads.
    on_poke: Mutex<Option<Poke>>,
    /// What happens in the store just before a leader's grant is recorded.
    on_grant: Mutex<Option<Poke>>,
    /// Leaders' notifications are delivered (off by default: the other tests say themselves
    /// when a follower looks).
    notifying: std::sync::atomic::AtomicBool,
    /// The followers told, each time.
    told: Mutex<Vec<String>>,
    /// What leaders' number says ([`FollowCheck::Granted`]'s `mark`), and whether something new
    /// comes right after it was told next.
    number: Mutex<(Option<u64>, bool)>,
}

type Poke = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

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
        let poke = req.header(search_es::xpack::ccr::AUTHORIZE_HEADER).is_some_and(|h| h.contains("refresh"));
        let hook = if poke { self.on_poke.lock().unwrap().take() } else { None };
        if let Some(hook) = hook {
            hook().await;
            return Err(EsError::new(500, "connect_transport_exception", "the leader's owner doesn't answer"));
        }
        let Some((id, secret)) = self.keys.lock().unwrap().get(target).cloned() else { return Err(EsError::new(500, "connect_transport_exception", "no key")) };
        req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{id}@{target}:{secret}"));
        req.headers.push(("Authorization".into(), format!("ApiKey {token}")));
        Ok(self.on_owner(req).await)
    }
    async fn follow_check(&self, local: &str, _alias: &str, leader: &str, index_uuid: &str) -> FollowCheck {
        if let Some(left) = self.checks_left.lock().unwrap().as_mut() {
            if *left == 0 {
                return FollowCheck::Denied("the key was invalidated".into());
            }
            *left -= 1;
        }
        let granted = self.grants.lock().unwrap().get(leader).is_some_and(|g| g.iter().any(|g| g.follower == local && g.index_uuid == index_uuid));
        let mark = {
            let mut n = self.number.lock().unwrap();
            let told = n.0;
            if std::mem::take(&mut n.1) {
                n.0 = told.map(|t| t + 1);
            }
            told.map(|t| t.to_string())
        };
        if granted { FollowCheck::Granted { leader: leader.to_string(), mark } } else { FollowCheck::Denied("the leader revoked the follower's access".into()) }
    }
}

#[async_trait]
impl FollowGrants for World {
    async fn grant(&self, leader: &str, grant: Grant) -> EsResult<()> {
        let hook = self.on_grant.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        let mut g = self.grants.lock().unwrap();
        let of = g.entry(leader.to_string()).or_default();
        of.retain(|x| !(x.follower == grant.follower && x.index_uuid == grant.index_uuid));
        of.push(grant);
        Ok(())
    }
    async fn load(&self, _leader: &str) -> EsResult<()> {
        Ok(())
    }
    async fn notify(&self, follower: &str, _leader: &str, index_uuid: &str) {
        self.told.lock().unwrap().push(follower.to_string());
        if self.notifying.load(Ordering::Relaxed) {
            for n in self.nodes() {
                n.follow_notified(follower, index_uuid);
            }
        }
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
    node_with(objects, id, world, leases, 64, 0).await
}

/// [`node`] whose clusters may have `max_indices` follower indices.
async fn node_with(objects: &search_store::Objects, id: &str, world: &Arc<World>, leases: &Arc<MemoryLeases>, max_indices: usize, retain_ms: u64) -> (Arc<Node>, Store) {
    let mut cfg = search_store::StoreConfig { node: id.to_string(), ..Default::default() };
    cfg.wal.sync_objects = true;
    // A point-in-time window (rolld keeps a day's states and commit points), or none.
    cfg.manifest_retain_ms = retain_ms;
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
            follow: FollowConfig { poll: Duration::from_secs(3600), checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, max_indices, ..FollowConfig::default() },
            ..NodeConfig::default()
        },
    );
    let leases: Arc<dyn Leases> = leases.clone();
    n.set_leases(leases);
    world.nodes.lock().unwrap().push(Arc::downgrade(&n));
    (n, store)
}

async fn call(n: &Arc<Node>, cluster: &str, method: &str, uri: &str, body: Value) -> (u16, Value) {
    call_as(n, cluster, "pw", method, uri, body).await
}

/// A request as `user` (a cluster's own credentials, or `<native user>@<cluster>`).
async fn call_as(n: &Arc<Node>, user: &str, password: &str, method: &str, uri: &str, body: Value) -> (u16, Value) {
    let raw = if body.is_null() { Vec::new() } else { serde_json::to_vec(&body).unwrap() };
    let mut r = EsRequest::json(method, uri, raw);
    r.headers.push(("authorization".into(), common::basic(user, password)));
    if std::env::var_os("FOLLOW_TEST_TRACE").is_some() {
        eprintln!("-> {user} {method} {uri}");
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
    let (n, store) = node_with(&objects, "n1", &world, &leases, 1, 0).await;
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
    let resumed = Box::pin(resumes_and_reports(&n)).await;
    Box::pin(unfollows(&n, &resumed)).await;
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// An unknown alias, a missing leader, an index the key doesn't replicate.
async fn refused_follows(n: &Arc<Node>) {
    let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "nope", "leader_index": "logs" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (404, Some("no_such_remote_cluster_exception")), "{v}");
    let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs-missing" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (404, Some("index_not_found_exception")), "{v}");
    // A name the key's replication access doesn't cover answers the same whether it exists or not.
    ok(n, "lead", "PUT", "/other", Value::Null).await;
    for name in ["other", "missing"] {
        let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": name })).await;
        assert_eq!((status, v["error"]["type"].as_str()), (403, Some("security_exception")), "{name}: {v}");
    }
    // The follower's own settings pass index creation's checks before the leader is asked.
    for (key, value) in [("index.roll.suggestions.source", json!("x")), ("index.bogus_setting", json!("1")), ("index.number_of_replicas", json!("banana")), ("index.max_result_window", json!(2_000_000_000_000u64))] {
        let (status, v) = call(n, "foll", "PUT", "/x/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs", "settings": { key: value } })).await;
        assert_eq!(status, 400, "{key}: {v}");
    }
    // A user of the follower cluster who may make follower indices but has no
    // `remote_indices` privilege on the leader's index follows nothing, and can't tell an
    // index that exists from one that doesn't.
    ok(n, "foll", "PUT", "/_security/role/copier", json!({ "indices": [{ "names": ["copy-*"], "privileges": ["manage_follow_index", "read"] }] })).await;
    ok(n, "foll", "PUT", "/_security/user/bob", json!({ "password": "bobpw123", "roles": ["copier"] })).await;
    let mut answers = Vec::new();
    for leader_index in ["logs", "missing"] {
        let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": leader_index })).await;
        answers.push((status, v["error"]["type"].as_str().map(str::to_string)));
    }
    assert_eq!(answers, vec![(403, Some("security_exception".to_string())); 2]);
    assert_eq!(call(n, "foll", "GET", "/copy-logs", Value::Null).await.0, 404, "nothing was made");
    assert!(n.get_loaded("lead").is_some());
    // With the privilege, the same user follows: tried below by the cluster's owner, and here
    // only as far as the leader's yes (the name is then refused: its role names `copy-*`).
    ok(n, "foll", "PUT", "/_security/role/copier", json!({ "indices": [{ "names": ["copy-*"], "privileges": ["manage_follow_index", "read"] }], "remote_indices": [{ "clusters": ["leader"], "names": ["logs"], "privileges": ["cross_cluster_replication"] }] })).await;
    let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "missing" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (403, Some("security_exception")), "its remote privileges name [logs] only: {v}");
    // A follower is every document and every field of its leader: remote privileges under
    // document or field level security (which a search through the link honours) authorize no
    // follow. The leader's yes shows as the 404 of a missing index its privileges cover.
    let copier = |extra: Value| {
        let mut remote = json!({ "clusters": ["leader"], "names": ["logs*"], "privileges": ["cross_cluster_replication", "read"] });
        remote.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "indices": [{ "names": ["copy-*"], "privileges": ["manage_follow_index", "read"] }], "remote_indices": [remote] })
    };
    for (extra, allowed) in [
        (json!({}), true),
        (json!({ "query": { "term": { "n": 1 } } }), false),
        (json!({ "field_security": { "grant": ["n"] } }), false),
        (json!({ "field_security": { "grant": ["*"] } }), true),
    ] {
        ok(n, "foll", "PUT", "/_security/role/copier", copier(extra.clone())).await;
        let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs-missing" })).await;
        let want = if allowed { (404, Some("index_not_found_exception")) } else { (403, Some("security_exception")) };
        assert_eq!((status, v["error"]["type"].as_str()), want, "{extra}: {v}");
        if !allowed {
            let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
            assert_eq!((status, v["error"]["type"].as_str()), (403, Some("security_exception")), "{extra}: {v}");
        }
    }
    assert_eq!(call(n, "foll", "GET", "/copy-logs", Value::Null).await.0, 404, "nothing was made");
    // A follower index is made with its leader's mapping, not what the follower cluster's
    // templates alone make. So a user who reads the follower's name under a document
    // restriction makes none (the document level security invariant,
    // docs/search/dls-invariant.md): a restriction of this cluster would read fields typed
    // by another cluster. The leader said yes (the role's remote privileges are whole), and
    // the same role without the query follows, as the cluster's owner does below.
    let restricted = |query: Value| {
        let mut local = json!({ "names": ["copy-*"], "privileges": ["manage_follow_index", "read"] });
        local.as_object_mut().unwrap().extend(query.as_object().unwrap().clone());
        json!({ "cluster": ["manage_ccr"], "indices": [local], "remote_indices": [{ "clusters": ["leader"], "names": ["logs*"], "privileges": ["cross_cluster_replication", "read"] }] })
    };
    ok(n, "foll", "PUT", "/_security/role/copier", restricted(json!({ "query": { "term": { "n": 1 } } }))).await;
    let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert!(status == 403 && v.to_string().contains("document restriction"), "a follow into a name its caller reads under a restriction: {status} {v}");
    assert_eq!(call(n, "foll", "GET", "/copy-logs", Value::Null).await.0, 404, "nothing was made");
    ok(n, "foll", "PUT", "/_security/role/copier", restricted(json!({}))).await;
    let (status, v) = call_as(n, "bob@foll", "bobpw123", "PUT", "/copy-logs/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!(status, 200, "the same role without the query follows: {v}");
    // Left as it was for the rows below: unfollowed and gone.
    for (method, uri) in [("POST", "/copy-logs/_ccr/pause_follow"), ("POST", "/copy-logs/_close"), ("POST", "/copy-logs/_ccr/unfollow"), ("DELETE", "/copy-logs")] {
        let (status, v) = call(n, "foll", method, uri, Value::Null).await;
        assert!(status < 300, "{method} {uri}: {status} {v}");
    }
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
    // Deletes that come through the by-query APIs are refused per document, as Elasticsearch
    // refuses them, and leave the follower and the cluster's other writes as they were.
    let before = docs(n, "foll", "logs-copy").await;
    ok(n, "foll", "PUT", "/src/_doc/d3?refresh=true", json!({ "n": 3 })).await;
    let refused = "a following engine does not accept operations without an assigned sequence number";
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_delete_by_query", json!({ "query": { "term": { "n": 1 } } })).await;
    assert_eq!((status, v["deleted"].as_i64(), v["failures"][0]["cause"]["reason"].as_str()), (403, Some(0), Some(refused)), "{v}");
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_update_by_query", json!({ "script": { "source": "ctx.op = 'delete'" }, "query": { "term": { "n": 2 } } })).await;
    assert_eq!((status, v["deleted"].as_i64(), v["failures"][0]["cause"]["reason"].as_str()), (403, Some(0), Some(refused)), "{v}");
    let (status, v) = call(n, "foll", "POST", "/_reindex", json!({ "source": { "index": "src" }, "dest": { "index": "logs-copy" }, "script": { "source": "ctx.op = 'delete'" } })).await;
    assert_eq!((status, v["deleted"].as_i64(), v["failures"][0]["cause"]["reason"].as_str()), (403, Some(0), Some(refused)), "{v}");
    assert_eq!(docs(n, "foll", "logs-copy").await, before);
    ok(n, "foll", "PUT", "/src/_doc/after?refresh=true", json!({ "n": 4 })).await;
    // The cluster's follower indices are capped (one here).
    let (status, v) = call(n, "foll", "PUT", "/logs-copy-2/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!(status, 400, "{v}");
    assert!(v["error"]["reason"].as_str().unwrap_or_default().contains("follower indices already"), "{v}");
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

/// Resume: a paused follower has no stats; resumed with tuning fields (which `_ccr/info`
/// echoes) it rebases and catches up; a resume while it follows is Elasticsearch's 400. The
/// leader's aliases and its parse-time settings reach it, and the others don't. Stats: per
/// shard, caught up. Paused again at the end. Returns the leader's documents then.
async fn resumes_and_reports(n: &Arc<Node>) -> BTreeMap<String, (i64, i64, String)> {
    let (status, v) = call(n, "foll", "GET", "/logs-copy/_ccr/stats", Value::Null).await;
    assert_eq!((status, v["error"]["type"].as_str()), (404, Some("resource_not_found_exception")), "a paused follower has no stats: {v}");
    assert_eq!(ok(n, "foll", "GET", "/_ccr/stats", Value::Null).await["follow_stats"]["indices"], json!([]));
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_ccr/resume_follow", json!({ "remote_cluster": "leader" })).await;
    assert_eq!((status, v["error"]["type"].as_str()), (400, Some("x_content_parse_exception")), "{v}");
    assert_eq!(ok(n, "foll", "POST", "/logs-copy/_ccr/resume_follow", json!({ "max_read_request_operation_count": 2048 })).await, json!({ "acknowledged": true }));
    let info = ok(n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!((info["follower_indices"][0]["status"].as_str(), info["follower_indices"][0]["parameters"]["max_read_request_operation_count"].as_i64()), (Some("active"), Some(2048)));
    let (status, v) = call(n, "foll", "POST", "/logs-copy/_ccr/resume_follow", Value::Null).await;
    assert_eq!((status, v["error"]["type"].as_str(), v["error"]["suppressed"].as_array().map(Vec::len)), (400, Some("resource_already_exists_exception"), Some(1)), "{v}");
    // While it follows, the leader's aliases and parse-time settings reach it (while it's paused
    // they don't, and a resume after such a setting changed is refused: the test below).
    ok(n, "lead", "POST", "/_aliases", json!({ "actions": [{ "add": { "index": "logs", "alias": "l-alias", "is_write_index": true } }] })).await;
    ok(n, "lead", "PUT", "/logs/_settings", json!({ "index.mapping.total_fields.limit": 2000, "index.max_result_window": 20000 })).await;
    index(n, "d10", json!({ "n": 10 })).await;
    settle(n).await;
    let leader = docs(n, "lead", "logs").await;
    assert_eq!(docs(n, "foll", "logs-copy").await, leader, "caught up with what came while it was paused");
    let aliases = ok(n, "foll", "GET", "/logs-copy/_alias", Value::Null).await;
    assert_eq!(aliases["logs-copy"]["aliases"], json!({ "l-alias": { "is_write_index": false } }));
    let settings = ok(n, "foll", "GET", "/logs-copy/_settings?flat_settings=true", Value::Null).await;
    let s = &settings["logs-copy"]["settings"];
    assert_eq!((s["index.mapping.total_fields.limit"].as_str(), s["index.max_result_window"].as_str()), (Some("2000"), None), "only parse-time settings follow: {s}");
    let stats = ok(n, "foll", "GET", "/logs-copy/_ccr/stats", Value::Null).await;
    let index = &stats["indices"][0];
    assert_eq!((index["index"].as_str(), index["total_global_checkpoint_lag"].as_i64(), index["shards"].as_array().map(Vec::len)), (Some("logs-copy"), Some(0), Some(2)), "{stats}");
    let shards = index["shards"].as_array().unwrap();
    assert!(shards.iter().all(|s| s["follower_global_checkpoint"] == s["leader_global_checkpoint"] && s["read_exceptions"] == json!([]) && s.get("fatal_exception").is_none()), "{stats}");
    assert!(shards.iter().map(|s| s["operations_written"].as_i64().unwrap()).sum::<i64>() >= 1, "{stats}");
    assert!(shards.iter().all(|s| s["follower_aliases_version"].as_i64() >= Some(2)), "{stats}");
    assert_eq!(ok(n, "foll", "GET", "/_ccr/stats", Value::Null).await["follow_stats"]["indices"][0]["index"], "logs-copy");
    ok(n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await;
    leader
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

async fn leader_uuid(n: &Arc<Node>) -> String {
    let v = ok(n, "lead", "GET", "/logs/_settings", Value::Null).await;
    v["logs"]["settings"]["index"]["uuid"].as_str().unwrap().to_string()
}

/// A leader and a follower of its index `logs` with `docs` documents, caught up: on one node,
/// or the leader on `n1` and the follower on `n2`.
async fn following(objects: &search_store::Objects, world: &Arc<World>, two_nodes: bool, docs_n: usize) -> ((Arc<Node>, Store), (Arc<Node>, Store)) {
    let leases = MemoryLeases::new();
    let lead = node(objects, "n1", world, &leases).await;
    let foll = if two_nodes { node(objects, "n2", world, &leases).await } else { lead.clone() };
    ok(&lead.0, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    for i in 0..docs_n {
        index(&lead.0, &format!("d{i}"), json!({ "n": i })).await;
    }
    link(world, &lead.0, &foll.0).await;
    ok(&foll.0, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!(docs(&foll.0, "foll", "logs-copy").await.len(), docs_n);
    (lead, foll)
}

/// A stop (here: a deleted leader index, with a drain) whose read fails once stays pending:
/// the next look brings the follower to its stop point before it lets go of the leader's
/// ranges.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_read_failed_once_still_reaches_its_stop_point() {
    let objects = search_store::test_objects("server-follow-stop-read");
    let world = Arc::new(World::default());
    let ((n, store), _) = following(&objects, &world, false, 3).await;
    // Every WAL object there is now was read by the follower already.
    let read_before: std::collections::HashSet<String> = objects.list(&search_store::keys::wal_prefix("n1")).await.unwrap().into_iter().map(|(k, _)| k).collect();
    for i in 3..6 {
        index(&n, &format!("d{i}"), json!({ "n": i })).await;
    }
    let acknowledged = docs(&n, "lead", "logs").await;
    assert_eq!(acknowledged.len(), 6);
    ok(&n, "lead", "DELETE", "/logs", Value::Null).await;
    // One read of the objects the follower hasn't read yet fails (a damaged answer).
    let mut saved = Vec::new();
    for (k, _) in objects.list(&search_store::keys::wal_prefix("n1")).await.unwrap() {
        if search_store::keys::parse_wal_key(&k).is_some() && !read_before.contains(&k) {
            let good = objects.get(&k).await.unwrap().unwrap();
            objects.put(&k, bytes::Bytes::from_static(b"this read fails")).await.unwrap();
            saved.push((k, good));
        }
    }
    assert!(!saved.is_empty());
    let l = n.get_loaded("foll").unwrap();
    assert!(l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await.is_err(), "the read failed");
    let fs = ShardId::new(follower_uuid(&n).await, 0);
    let pending = store.read_manifest("foll", &fs).await.unwrap().unwrap();
    assert_eq!(pending.follow.as_ref().map(|f| f.state), Some(FollowState::Stopping), "the stop point is written and still names the ranges");
    assert!(!pending.wal.is_empty());
    // A look while the store still fails changes nothing; once it is healthy, the stop ends.
    assert!(l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await.is_err());
    assert_eq!(store.read_manifest("foll", &fs).await.unwrap().unwrap().follow.map(|f| f.state), Some(FollowState::Stopping));
    for (k, good) in saved {
        objects.put(&k, good).await.unwrap();
    }
    settle(&n).await;
    let m = store.read_manifest("foll", &fs).await.unwrap().unwrap();
    assert!(m.wal.is_empty() && m.follow.as_ref().unwrap().state == FollowState::Stopped, "{m:?}");
    assert_eq!(docs(&n, "foll", "logs-copy").await, acknowledged, "every acknowledged document, applied before the ranges were let go");
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A stop that arrives in the look right after a rebase (here: the leader's answer turns into
/// a denial between the rebase and the tail). The follower keeps what it served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_right_after_a_rebase_keeps_what_the_follower_served() {
    let objects = search_store::test_objects("server-follow-stop-rebase");
    let world = Arc::new(World::default());
    let ((n1, _store1), (n2, store2)) = following(&objects, &world, true, 4).await;
    let served = docs(&n2, "foll", "logs-copy").await;
    // The leader's owner is gone without a flush; n2 takes it over (a new tenure: a new commit
    // point, the old range frozen), with exactly the documents it had.
    assert!(n1.force_unload("lead").await);
    assert_eq!(docs(&n2, "lead", "logs").await, served);
    // The next look is granted (it rebases); the one after it is denied.
    *world.checks_left.lock().unwrap() = Some(1);
    settle(&n2).await;
    let info = ok(&n2, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!(info["follower_indices"][0]["status"], "paused", "{info}");
    let m = store2.read_manifest("foll", &ShardId::new(follower_uuid(&n2).await, 0)).await.unwrap().unwrap();
    assert!(m.wal.is_empty() && m.follow.as_ref().unwrap().state == FollowState::Stopped, "{m:?}");
    assert_eq!(docs(&n2, "foll", "logs-copy").await, served, "a paused follower serves what it served before the pause");
    // And from its own segments alone.
    assert!(n2.unload("foll").await);
    assert_eq!(docs(&n2, "foll", "logs-copy").await, served);
    n1.shutdown(Duration::from_secs(30)).await.unwrap();
    n2.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// One more operation of the leader's tenure `tenure`, shipped by `store` (a deposed owner's
/// node) to object storage: `id` at `seq_no`.
async fn ship_as(store: &Store, leader_shard: &ShardId, tenure: u64, id: &str, seq_no: i64) {
    use search_es::engine::LoggedOp;
    let w = store.wal().shard_at("lead", leader_shard, tenure).unwrap();
    let op = search_server::persist::record::encode(&LoggedOp::Index { id, routing: None, source: br#"{"n":666}"#, seq_no, primary_term: 1, version: 1 });
    let lsn = w.append(seq_no, &op).unwrap();
    store.wal().durable_remote(lsn).await.unwrap();
}

/// The leader's open range and its tenure, from its newest commit point.
async fn leader_tenure(store: &Store, leader_shard: &ShardId) -> u64 {
    let m = store.read_manifest("lead", leader_shard).await.unwrap().unwrap();
    m.wal.iter().find(|w| w.to.is_none()).and_then(|w| w.epoch).expect("the leader's open range, with its epoch")
}

/// The leader moves to another node; its deposed owner ships one more operation after the new
/// owner froze the old range; then the leader index is deleted. The follower's drain doesn't
/// apply the deposed owner's operation: the leader never had it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_never_applies_a_deposed_owners_late_operation() {
    let objects = search_store::test_objects("server-follow-drain-deposed");
    let world = Arc::new(World::default());
    let ((n1, store1), (n2, _store2)) = following(&objects, &world, true, 3).await;
    let leader_shard = ShardId::new(leader_uuid(&n1).await, 0);
    let tenure = leader_tenure(&store1, &leader_shard).await;
    // n1 is deposed without knowing (its cluster instance is dropped; its store goes on), and
    // n2 takes the leader over: tenure 2 replays, says what it adopted and freezes tenure 1's
    // range.
    assert!(n1.force_unload("lead").await);
    let leader_docs = docs(&n2, "lead", "logs").await;
    assert_eq!(leader_docs.len(), 3);
    assert!(leader_tenure(&store1, &leader_shard).await > tenure);
    // After the freeze, so outside the leader's history for good.
    ship_as(&store1, &leader_shard, tenure, "ghost", 3).await;
    assert!(!docs(&n2, "lead", "logs").await.contains_key("ghost"));
    ok(&n2, "lead", "DELETE", "/logs", Value::Null).await;
    // The follower looks: its leader index is gone, and the range it was reading belongs to
    // a tenure that isn't the leader's last.
    settle(&n2).await;
    assert_eq!(docs(&n2, "foll", "logs-copy").await, leader_docs, "nothing of a deposed owner that its leader never kept");
    n1.shutdown(Duration::from_secs(30)).await.unwrap();
    n2.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// The leader's ownership moves while the follower looks at it (after the look's first
/// listings, before its reads), and the deposed owner ships one more operation: the look
/// doesn't stand, and nothing it read is applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_during_a_look_applies_nothing_of_it() {
    let objects = search_store::test_objects("server-follow-look-takeover");
    let world = Arc::new(World::default());
    let ((n, store), _) = following(&objects, &world, false, 3).await;
    let before = docs(&n, "foll", "logs-copy").await;
    let leader_shard = ShardId::new(leader_uuid(&n).await, 0);
    let tenure = leader_tenure(&store, &leader_shard).await;
    // The tenure's adoption record is gone, so the next look asks the leader's owner for it:
    // that is when another node claims the leader, and the old owner's node ships once more.
    objects.delete(&search_store::keys::adopted_key("lead", tenure)).await.unwrap();
    let other = Store::open(objects.clone(), cache_dir("claimer"), search_store::StoreConfig { node: "n9".into(), ..Default::default() }).await.unwrap();
    let (claimer, shipper, shard) = (other.clone(), store.clone(), leader_shard.clone());
    *world.on_poke.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            assert!(claimer.claim_next("lead").await.unwrap() > tenure);
            ship_as(&shipper, &shard, tenure, "ghost", 3).await;
        })
    }));
    let l = n.get_loaded("foll").unwrap();
    let _ = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await;
    assert!(world.on_poke.lock().unwrap().is_none(), "the look asked the leader's owner");
    assert_eq!(docs(&n, "foll", "logs-copy").await, before, "an operation read under a marker that moved is never applied");
    other.close().await.unwrap();
    // (The leader on this node was deposed by the claim: its unload is refused its writes.)
    let _ = n.shutdown(Duration::from_secs(30)).await;
}

/// After the follower's last look its leader index gets a document with a new field (a dynamic
/// mapping update) and is deleted, and the leader cluster writes eight states of its own before
/// the follower looks again. With a point-in-time window the drain finds the index's last
/// mapping in an older state and applies the document. Without one no state has the index any
/// more: the drain holds the document (the stop stays pending, the leader's ranges kept) and
/// `_ccr/info` says so. Never applied with the wrong mapping, never dropped.
async fn drain_after_more_states(tag: &str, retain_ms: u64) {
    let objects = search_store::test_objects(tag);
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, store) = node_with(&objects, "n1", &world, &leases, 64, retain_ms).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert_eq!(docs(&n, "foll", "logs-copy").await.len(), 1);
    index(&n, "tagged", json!({ "n": 1, "tag": "x" })).await;
    let acknowledged = docs(&n, "lead", "logs").await;
    ok(&n, "lead", "DELETE", "/logs", Value::Null).await;
    for i in 0..8 {
        ok(&n, "lead", "PUT", &format!("/other-{i}"), json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    }
    let l = n.get_loaded("foll").unwrap();
    let settled = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await;
    let info = ok(&n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    let shard = ShardId::new(follower_uuid(&n).await, 0);
    let state = store.read_manifest("foll", &shard).await.unwrap().unwrap().follow.map(|f| f.state);
    if retain_ms > 0 {
        settled.unwrap();
        assert_eq!(docs(&n, "foll", "logs-copy").await, acknowledged, "the drain kept every acknowledged document");
        assert_eq!(state, Some(FollowState::Stopped));
    } else {
        assert!(settled.is_err());
        assert_eq!(docs(&n, "foll", "logs-copy").await.keys().collect::<Vec<_>>(), ["d0"], "nothing applied with a mapping that lacks its fields");
        assert_eq!(state, Some(FollowState::Stopping), "the stop holds, and with it the leader's ranges");
        assert_eq!(info["follower_indices"][0]["status"], "paused", "{info}");
        assert!(info["follower_indices"][0]["fatal_exception"]["reason"].as_str().is_some_and(|r| r.contains("can't finish stopping")), "{info}");
    }
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_finds_the_last_mapping_in_any_retained_state() {
    drain_after_more_states("server-follow-drain-window", 3_600_000).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_holds_what_no_retained_mapping_can_take() {
    drain_after_more_states("server-follow-drain-hold", 0).await;
}

/// The way out of a follower held for good (a drain no retained mapping can take, as above):
/// pause just pauses, an unfollow says what holds it (409) unless it chooses to drop it, and
/// then names what it dropped. What came after the held operation is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_follower_is_paused_and_unfollowed_by_dropping_what_holds_it() {
    let objects = search_store::test_objects("server-follow-stuck-exit");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, store) = node_with(&objects, "n1", &world, &leases, 64, 0).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    for (id, doc) in [("d1", json!({ "n": 1 })), ("tagged", json!({ "n": 2, "tag": "x" })), ("d2", json!({ "n": 3 }))] {
        index(&n, id, doc).await;
    }
    ok(&n, "lead", "DELETE", "/logs", Value::Null).await;
    for i in 0..8 {
        ok(&n, "lead", "PUT", &format!("/other-{i}"), json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    }
    let l = n.get_loaded("foll").unwrap();
    let held = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await.unwrap_err();
    assert_eq!(held.status, 409, "{}", held.reason());
    // Paused, though its stop can't finish.
    assert_eq!(ok(&n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await, json!({ "acknowledged": true }));
    let info = ok(&n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await;
    assert_eq!(info["follower_indices"][0]["status"], "paused");
    ok(&n, "foll", "POST", "/logs-copy/_close", Value::Null).await;
    // An unfollow drops nothing it wasn't told to: it says what holds the follower.
    let (status, v) = call(&n, "foll", "POST", "/logs-copy/_ccr/unfollow", Value::Null).await;
    assert_eq!((status, v["error"]["type"].as_str()), (409, Some("illegal_state_exception")), "{v}");
    let reason = v["error"]["reason"].as_str().unwrap();
    assert!(reason.contains("can't apply") && reason.contains("drop_held_operations"), "{reason}");
    assert_eq!(call(&n, "foll", "POST", "/logs-copy/_ccr/unfollow?drop_held_operations=yes", Value::Null).await.0, 400, "a boolean, as Elasticsearch parses one");
    let v = ok(&n, "foll", "POST", "/logs-copy/_ccr/unfollow?drop_held_operations=true", Value::Null).await;
    assert_eq!((v["acknowledged"].as_bool(), v["dropped_operations"].as_i64(), v["dropped"][0]["id"].as_str()), (Some(true), Some(1), Some("tagged")), "{v}");
    ok(&n, "foll", "POST", "/logs-copy/_open", Value::Null).await;
    assert_eq!(docs(&n, "foll", "logs-copy").await.keys().collect::<Vec<_>>(), ["d0", "d1", "d2"]);
    let shard = ShardId::new(follower_uuid(&n).await, 0);
    assert!(store.read_manifest("foll", &shard).await.unwrap().unwrap().wal.is_empty(), "its commit point names none of the leader's WAL");
    assert!(!l.data.as_ref().unwrap().follow_busy(&l.cluster), "nothing holds the cluster loaded or the leader's WAL any more");
    ok(&n, "foll", "PUT", "/logs-copy/_doc/mine?refresh=true", json!({ "n": 9 })).await;
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// Resume asks the leader again, as a follow does: a user who may manage follower indices but
/// whose `remote_indices` don't carry replication of the leader index can't undo a pause (403),
/// and a follower paused because its grant went resumes once the leader says yes again (the
/// grant is recorded anew), then catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_follower_resumes_only_as_its_leader_allows() {
    let objects = search_store::test_objects("server-follow-resume-auth");
    let world = Arc::new(World::default());
    let ((n, _store), _) = following(&objects, &world, false, 2).await;
    ok(&n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await;
    ok(&n, "foll", "PUT", "/_security/role/pauser", json!({ "cluster": ["manage_ccr"], "indices": [{ "names": ["logs-copy"], "privileges": ["manage_follow_index", "read"] }] })).await;
    ok(&n, "foll", "PUT", "/_security/user/carol", json!({ "password": "carolpw123", "roles": ["pauser"] })).await;
    let (status, v) = call_as(&n, "carol@foll", "carolpw123", "POST", "/logs-copy/_ccr/resume_follow", Value::Null).await;
    assert_eq!((status, v["error"]["type"].as_str()), (403, Some("security_exception")), "the leader decides a resume as it decides a follow: {v}");
    assert_eq!(ok(&n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await["follower_indices"][0]["status"], "paused");
    // The grant goes (as a revoked key's does): the follower, resumed, pauses itself.
    ok(&n, "foll", "POST", "/logs-copy/_ccr/resume_follow", Value::Null).await;
    world.grants.lock().unwrap().clear();
    index(&n, "d2", json!({ "n": 2 })).await;
    let l = n.get_loaded("foll").unwrap();
    let _ = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await;
    assert_eq!(ok(&n, "foll", "GET", "/logs-copy/_ccr/info", Value::Null).await["follower_indices"][0]["status"], "paused");
    // Access is the leader's to give back: its yes to the resume records the grant again.
    assert_eq!(ok(&n, "foll", "POST", "/logs-copy/_ccr/resume_follow", Value::Null).await, json!({ "acknowledged": true }));
    assert_eq!(world.grants.lock().unwrap().values().map(Vec::len).sum::<usize>(), 1);
    settle(&n).await;
    assert_eq!(docs(&n, "foll", "logs-copy").await, docs(&n, "lead", "logs").await);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// The leader index's settings that reach its follower are those Elasticsearch 9.5.5 copies,
/// replayed from a capture of it (`fixtures/ccr-settings-9.5.5.json`): dynamic ones, and static
/// ones changed while the leader index was closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_leaders_settings_reach_its_follower_as_on_elasticsearch() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/ccr-settings-9.5.5.json")).unwrap();
    let objects = search_store::test_objects("server-follow-settings-fixture");
    let world = Arc::new(World::default());
    let ((n, _store), _) = following(&objects, &world, false, 1).await;
    let mut changed = std::collections::BTreeSet::new();
    for step in fixture["steps"].as_array().unwrap() {
        let (method, uri) = step["req"].as_str().unwrap().split_once(' ').unwrap();
        let (status, v) = call(&n, "lead", method, uri, step["body"].clone()).await;
        assert_eq!(status, step["status"].as_u64().unwrap() as u16, "{method} {uri}: {v}");
        changed.extend(step["body"].as_object().into_iter().flat_map(|b| b.keys().cloned()));
    }
    settle(&n).await;
    let settings = ok(&n, "foll", "GET", "/logs-copy/_settings?flat_settings=true", Value::Null).await;
    let got: serde_json::Map<String, Value> = settings["logs-copy"]["settings"].as_object().unwrap().iter().filter(|(k, _)| changed.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
    assert_eq!(Value::Object(got), fixture["follower_settings"]);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A paused follower whose leader changed a setting both must share is refused its resume, as
/// on Elasticsearch 9.5.5: replayed from a capture of it (`fixtures/ccr-resume-settings-9.5.5.json`:
/// static settings changed with the leader closed, then a dynamic one), answer for answer, and
/// the follower stays paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_after_the_leaders_shared_settings_changed_is_refused_as_on_elasticsearch() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/ccr-resume-settings-9.5.5.json")).unwrap();
    let objects = search_store::test_objects("server-follow-resume-settings");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    link(&world, &n, &n).await;
    for step in fixture["steps"].as_array().unwrap() {
        let (method, uri) = step["req"].as_str().unwrap().split_once(' ').unwrap();
        let cluster = if uri.starts_with("/copy") { "foll" } else { "lead" };
        let (status, v) = call(&n, cluster, method, uri, step["body"].clone()).await;
        assert_eq!(status, step["status"].as_u64().unwrap() as u16, "{method} {uri}: {v}");
        if let Some(want) = step.get("response") {
            assert_eq!((&v["error"]["type"], &v["error"]["reason"]), (&want["error"]["type"], &want["error"]["reason"]), "{method} {uri}");
            let follower = uri.split('/').nth(1).unwrap();
            let info = ok(&n, "foll", "GET", &format!("/{follower}/_ccr/info"), Value::Null).await;
            assert_eq!(info["follower_indices"][0]["status"], "paused");
        }
    }
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// Notification: the leader's owner tells the follower when it ships what the follower reads,
/// so a follower whose poll is an hour away has the leader's new documents at once. With
/// notifications lost, the same follower reads nothing until its poll (or a look) comes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_reads_what_its_leader_ships_when_told() {
    let objects = search_store::test_objects("server-follow-notify");
    let world = Arc::new(World::default());
    let ((n, _store), _) = following(&objects, &world, false, 2).await;
    index(&n, "quiet", json!({ "n": 1 })).await;
    let shipped = n.get_loaded("lead").unwrap().data.as_ref().unwrap().clone();
    shipped.store().wal().sync_remote().await.unwrap();
    assert!(!docs(&n, "foll", "logs-copy").await.contains_key("quiet"), "nobody told it, and its poll is an hour away");
    world.notifying.store(true, Ordering::Relaxed);
    index(&n, "told", json!({ "n": 2 })).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !docs(&n, "foll", "logs-copy").await.contains_key("told") {
        assert!(std::time::Instant::now() < deadline, "the leader's notification reached the follower");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(docs(&n, "foll", "logs-copy").await, docs(&n, "lead", "logs").await);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// Not a test (`--ignored`): how many looks a follower index takes at its leader, with the
/// leader's notifications (slice 1b) and without them (slice 1a's polling), while the leader is
/// idle, while it takes a write a second, and while it takes writes back to back. Scaled by ten: a poll of 100 ms and an idle poll of
/// 3 s stand for rolld's 1 s and 30 s, and each 30 s window for five minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn probe_follow_looks() {
    let objects = search_store::test_objects("server-follow-probe-looks");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    let foll = n.get_loaded("foll").unwrap();
    let data = foll.data.as_ref().unwrap().clone();
    data.set_follow_config(FollowConfig { poll: Duration::from_millis(100), idle_poll: Duration::from_secs(3), checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, ..FollowConfig::default() });
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    let window = Duration::from_secs(30);
    let mut next = 1;
    for (mode, silent) in [("polling (1a)", true), ("notified (1b)", false)] {
        world.notifying.store(!silent, Ordering::Relaxed);
        for writes in [0u32, 1, 2] {
            // Settle into the mode first: an idle poll's worth of quiet.
            tokio::time::sleep(Duration::from_secs(4)).await;
            let before = data.follow_looks.load(Ordering::Relaxed);
            let start = std::time::Instant::now();
            while start.elapsed() < window {
                if writes > 0 {
                    index(&n, &format!("w{next}"), json!({ "n": next })).await;
                    next += 1;
                }
                if writes < 2 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            let looks = data.follow_looks.load(Ordering::Relaxed) - before;
            let what = ["idle leader", "a write a second", "writes back to back"][writes as usize];
            eprintln!("PROBE looks {mode}, {what}: {looks} in {window:?} (scaled: {looks} looks per 5 min)");
        }
    }
    assert_eq!(docs(&n, "foll", "logs-copy").await, docs(&n, "lead", "logs").await);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A follower that goes by its leader's number looks when it's another one, and again for what came
/// while it looked. Without a number it looks every time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_comes_during_a_look_is_looked_for() {
    let objects = search_store::test_objects("server-follow-number");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    let foll = n.get_loaded("foll").unwrap();
    let data = foll.data.as_ref().unwrap().clone();
    let idle = Duration::from_millis(50);
    data.set_follow_config(FollowConfig { poll: idle, idle_poll: idle, checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, full_look: Duration::from_secs(86_400 * 3650), ..FollowConfig::default() });
    *world.number.lock().unwrap() = (Some(1), false);
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    let looks = || data.follow_looks.load(Ordering::Relaxed);
    // How many looks there were once none came for twenty times as long as it waits between two.
    let quiet = async || {
        for _ in 0..30 {
            let before = looks();
            tokio::time::sleep(idle * 20).await;
            if looks() == before {
                return before;
            }
        }
        panic!("it never stopped looking");
    };
    let before = quiet().await;
    *world.number.lock().unwrap() = (Some(2), false);
    assert_eq!(quiet().await, before + 1, "another number, one look");
    *world.number.lock().unwrap() = (Some(3), true);
    assert_eq!(quiet().await, before + 3, "and one more for what came during it");
    assert_eq!(*world.number.lock().unwrap(), (Some(4), false));
    *world.number.lock().unwrap() = (None, false);
    tokio::time::sleep(idle * 20).await;
    assert!(looks() > before + 6, "{} looks", looks() - before - 3);
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A write just before its index gets its first follower, which may not be in object storage yet when that one looks first: it's told
/// of it, though nothing is written after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_just_before_the_first_follow_is_told() {
    let objects = search_store::test_objects("server-follow-before");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    let writes = n.clone();
    *world.on_grant.lock().unwrap() = Some(Box::new(move || Box::pin(async move { index(&writes, "d1", json!({ "n": 1 })).await })));
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    let began = std::time::Instant::now();
    while world.told.lock().unwrap().is_empty() {
        assert!(began.elapsed() < Duration::from_secs(10), "nobody told the follower");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A shard's first write after its cluster was loaded is logged on another way than the next ones. Its
/// followers are told of it all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_write_after_a_load_is_told() {
    let objects = search_store::test_objects("server-follow-first");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    for round in 1..=3 {
        assert!(n.unload("lead").await);
        // (Whatever was still to be told.)
        tokio::time::sleep(Duration::from_millis(100)).await;
        world.told.lock().unwrap().clear();
        ok(&n, "lead", "GET", "/logs/_count", Value::Null).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(world.told.lock().unwrap().is_empty(), "nothing was written");
        index(&n, &format!("d{round}"), json!({ "n": round })).await;
        let began = std::time::Instant::now();
        while world.told.lock().unwrap().is_empty() {
            assert!(began.elapsed() < Duration::from_secs(10), "round {round}: nobody told the follower");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// The leader's owner is deposed while it authorizes a follow (another node claims the leader
/// just before the grant is recorded, so it read the leader's grants without this one and would
/// never revoke it): the grant is given back and nothing follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deposed_leader_owner_gives_its_grant_back() {
    let objects = search_store::test_objects("server-follow-grant-deposed");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, _store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 } })).await;
    link(&world, &n, &n).await;
    let other = Store::open(objects.clone(), cache_dir("claimer"), search_store::StoreConfig { node: "n9".into(), ..Default::default() }).await.unwrap();
    let claimer = other.clone();
    *world.on_grant.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            claimer.claim_next("lead").await.unwrap();
        })
    }));
    let (status, v) = call(&n, "foll", "PUT", "/logs-copy/_ccr/follow", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    assert!(world.on_grant.lock().unwrap().is_none(), "the leader got as far as its grant");
    assert_ne!(status, 200, "{v}");
    assert!(world.grants.lock().unwrap().values().all(Vec::is_empty), "no grant outlives the owner that couldn't stand behind it");
    assert_eq!(call(&n, "foll", "GET", "/logs-copy", Value::Null).await.0, 404);
    other.close().await.unwrap();
    // (The leader on this node was deposed by the claim: its unload is refused its writes.)
    let _ = n.shutdown(Duration::from_secs(30)).await;
}

/// A crash after the stop point is durable and before the flush: the next load replays exactly
/// the closed ranges (the leader's records, under the leader's index uuid), finishes the stop,
/// and applies nothing the leader wrote after the stop point.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_finishes_a_stop_at_exactly_its_stop_point() {
    let objects = search_store::test_objects("server-follow-stop-load");
    let world = Arc::new(World::default());
    let ((n, store), _) = following(&objects, &world, false, 3).await;
    for i in 3..6 {
        index(&n, &format!("d{i}"), json!({ "n": i })).await;
    }
    settle(&n).await;
    let served = docs(&n, "foll", "logs-copy").await;
    assert_eq!(served.len(), 6);
    let fs = ShardId::new(follower_uuid(&n).await, 0);
    // The follower's commit point while it follows (the cursor is in it: checkpoints are
    // written at once here).
    let following = store.read_manifest("foll", &fs).await.unwrap().unwrap();
    let f = following.follow.clone().unwrap();
    assert_eq!(f.state, FollowState::Following);
    ok(&n, "foll", "POST", "/logs-copy/_ccr/pause_follow", Value::Null).await;
    // The leader goes on after the pause.
    index(&n, "d6", json!({ "n": 6 })).await;
    // As if the node had crashed after the stop point and before the flush: the newest commit
    // point is the stop point (the ranges closed at the cursor), nothing flushed.
    let mut stop = following.clone();
    let closed = search_store::close_at_cursor(&following.wal, &search_store::TailProgress { cursor: f.cursor.clone() });
    let sf = stop.follow.as_mut().unwrap();
    sf.state = FollowState::Stopping;
    sf.cursor = closed.iter().map(|s| s.to).collect();
    stop.wal = closed;
    store.write_follow_manifest("foll", &fs, &stop).await.unwrap();
    assert!(n.force_unload("foll").await);
    assert_eq!(docs(&n, "foll", "logs-copy").await, served, "exactly the stop point");
    let m = store.read_manifest("foll", &fs).await.unwrap().unwrap();
    assert!(m.wal.is_empty() && m.follow.as_ref().unwrap().state == FollowState::Stopped, "{m:?}");
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// An operation that reaches the follower before the mapping it was written with (here: its
/// field isn't in a `strict` mapping yet) is held with everything after it, never dropped or
/// applied in part, and applied once the leader's mapping arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operation_ahead_of_its_mapping_is_held_until_the_mapping_arrives() {
    let objects = search_store::test_objects("server-follow-held");
    let world = Arc::new(World::default());
    let leases = MemoryLeases::new();
    let (n, store) = node(&objects, "n1", &world, &leases).await;
    ok(&n, "lead", "PUT", "/logs", json!({ "settings": { "number_of_shards": 1, "number_of_replicas": 0 }, "mappings": { "dynamic": "strict", "properties": { "n": { "type": "integer" } } } })).await;
    index(&n, "d0", json!({ "n": 0 })).await;
    link(&world, &n, &n).await;
    ok(&n, "foll", "PUT", "/logs-copy/_ccr/follow?wait_for_active_shards=1", json!({ "remote_cluster": "leader", "leader_index": "logs" })).await;
    // Two operations in the leader's log: the first uses a field the follower's mapping doesn't
    // have yet (as when its WAL object is read before the state that maps it), the second one
    // it has.
    let leader_shard = ShardId::new(leader_uuid(&n).await, 0);
    let tenure = leader_tenure(&store, &leader_shard).await;
    {
        use search_es::engine::LoggedOp;
        let w = store.wal().shard_at("lead", &leader_shard, tenure).unwrap();
        let ahead = search_server::persist::record::encode(&LoggedOp::Index { id: "ahead", routing: None, source: br#"{"n":1,"tag":"new"}"#, seq_no: 1, primary_term: 1, version: 1 });
        w.append(1, &ahead).unwrap();
        store.wal().sync_remote().await.unwrap();
        let after = search_server::persist::record::encode(&LoggedOp::Index { id: "after", routing: None, source: br#"{"n":2}"#, seq_no: 2, primary_term: 1, version: 1 });
        let lsn = w.append(2, &after).unwrap();
        store.wal().durable_remote(lsn).await.unwrap();
    }
    settle(&n).await;
    let held: Vec<String> = docs(&n, "foll", "logs-copy").await.into_keys().collect();
    assert_eq!(held, ["d0"], "the operation is held, and so is the one after it");
    // The leader's mapping arrives: both are applied, whole.
    ok(&n, "lead", "PUT", "/logs/_mapping", json!({ "properties": { "tag": { "type": "keyword" } } })).await;
    settle(&n).await;
    let got = docs(&n, "foll", "logs-copy").await;
    assert_eq!(got.keys().map(String::as_str).collect::<Vec<_>>(), ["after", "ahead", "d0"]);
    assert_eq!(got["ahead"], (1, 1, r#"{"n":1,"tag":"new"}"#.to_string()));
    let v = ok(&n, "foll", "POST", "/logs-copy/_search", json!({ "query": { "term": { "tag": "new" } } })).await;
    assert_eq!(v["hits"]["total"]["value"], 1, "indexed with the field: {v}");
    n.shutdown(Duration::from_secs(30)).await.unwrap();
}

/// A rebase whose commit point is written and can't be opened (a segment of the leader's that
/// can't be fetched) writes it once: later looks open the same one, `held_at` included, so a
/// follower that is stuck lets go of its leader's WAL like any that makes no progress.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebase_that_cant_open_writes_its_commit_point_once() {
    let objects = search_store::test_objects("server-follow-stuck-rebase");
    let world = Arc::new(World::default());
    let ((n1, _store1), (n2, store2)) = following(&objects, &world, true, 3).await;
    let fs = ShardId::new(follower_uuid(&n2).await, 0);
    // The leader commits (a new commit point with a segment the follower's node doesn't have),
    // and the segment can't be fetched.
    index(&n1, "d3", json!({ "n": 3 })).await;
    ok(&n1, "lead", "POST", "/logs/_flush", Value::Null).await;
    let leader = docs(&n1, "lead", "logs").await;
    let mut hidden = Vec::new();
    for (k, _) in objects.list(search_store::keys::SEG_PREFIX).await.unwrap() {
        let data = objects.get(&k).await.unwrap().unwrap();
        objects.delete(&k).await.unwrap();
        hidden.push((k, data));
    }
    assert!(!hidden.is_empty());
    let l = n2.get_loaded("foll").unwrap();
    let data = l.data.as_ref().unwrap();
    assert!(data.follow_settle(&l.cluster, None).await.is_err(), "the new base can't be opened");
    let first = store2.read_manifest("foll", &fs).await.unwrap().unwrap();
    let before = docs(&n2, "foll", "logs-copy").await;
    assert_eq!(before.len(), 3, "the follower serves what it served");
    for _ in 0..3 {
        assert!(data.follow_settle(&l.cluster, None).await.is_err());
    }
    let again = store2.read_manifest("foll", &fs).await.unwrap().unwrap();
    assert_eq!((again.generation, again.follow.as_ref().map(|f| f.held_at)), (first.generation, first.follow.as_ref().map(|f| f.held_at)), "nothing written again, and no newer hold");
    // The segment is back: the same commit point opens, and the follower has its leader's
    // documents.
    for (k, data) in hidden {
        objects.put(&k, data).await.unwrap();
    }
    settle(&n2).await;
    assert_eq!(docs(&n2, "foll", "logs-copy").await, leader);
    n1.shutdown(Duration::from_secs(30)).await.unwrap();
    n2.shutdown(Duration::from_secs(30)).await.unwrap();
}
