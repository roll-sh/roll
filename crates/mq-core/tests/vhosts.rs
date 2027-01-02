//! A vhost is the one it was made as, whatever else gets its name, and on whichever node.

use bytes::Bytes;
use mq_core::auth::{Permission, TopicPermission, User};
use mq_core::exchange::Dest;
use mq_core::policy::Policy;
use mq_core::error::{NOT_FOUND, PRECONDITION_FAILED, RESOURCE_LOCKED};
use mq_core::log::MemStore;
use mq_core::meta::{Change, MemMeta, MetaStore, key, kind};
use mq_core::vhost::{DeclareQueue, OPERATOR, VHost, VHostInfo};
use mq_core::{Broker, BrokerConfig, Message, Properties};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The nodes' metadata. An answer to `get_versioned` takes a moment to arrive, so two nodes can both have read a row before either
/// writes it.
struct Meta(Arc<MemMeta>, Late, Refused);

/// Rows of this kind can't be read.
type Refused = Arc<parking_lot::Mutex<Option<&'static str>>>;

/// A row that takes so many seconds to arrive, once. With `written ` before its key: the answer to writing it does.
type Late = Arc<parking_lot::Mutex<Option<(&'static str, String, u64)>>>;

#[async_trait::async_trait]
impl MetaStore for Meta {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        let wrote = self.0.write_of(of, kind, key, value, expected).await;
        let late = self.1.lock().take_if(|(k, x, _)| *k == kind && x.strip_prefix("written ") == Some(key));
        if let Some((_, _, secs)) = late {
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
        wrote
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        anyhow::ensure!(*self.2.lock() != Some(kind), "out of reach");
        let row = self.0.get(kind, key).await;
        let late = self.1.lock().take_if(|(k, x, _)| *k == kind && x == key);
        if let Some((_, _, secs)) = late {
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
        row
    }
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        self.0.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.0.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        self.0.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        self.0.cas(kind, key, expected, value).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        let row = self.0.get_versioned(kind, key).await;
        let late = self.1.lock().take_if(|(k, x, _)| *k == kind && x == key);
        tokio::time::sleep(late.map_or(Duration::from_millis(5), |(_, _, secs)| Duration::from_secs(secs))).await;
        row
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        self.0.changes_since(version).await
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

struct Node(Arc<Broker>, i64, Late, Refused);

impl std::ops::Deref for Node {
    type Target = Arc<Broker>;
    fn deref(&self) -> &Arc<Broker> {
        &self.0
    }
}

impl Node {
    async fn start(meta: &Arc<MemMeta>) -> Node {
        Node::start_with(meta, 0).await
    }

    /// `idle`: after how many ms it lets go of a vhost that nobody uses. It loads those only when somebody comes.
    async fn start_with(meta: &Arc<MemMeta>, idle: u64) -> Node {
        let from = meta.changes_since(0).await.unwrap().1;
        let (late, refused) = (Late::default(), Refused::default());
        let store = Arc::new(Meta(meta.clone(), late.clone(), refused.clone()));
        Node(Broker::start(BrokerConfig { vhost_idle_suspend_ms: idle, ..Default::default() }, store, MemStore::new()).await.unwrap(), from, late, refused)
    }

    /// What `mq-cluster` does with the feed.
    async fn follow(&mut self) {
        let (changes, latest) = self.0.meta.changes_since(self.1).await.unwrap();
        self.0.apply_changes(changes).await;
        self.1 = latest;
    }

    fn id(&self, vhost: &str) -> Option<String> {
        self.0.vhost(vhost).and_then(|vh| vh.info.read().id.clone())
    }
}

fn named(name: &str) -> VHostInfo {
    VHostInfo { name: name.into(), ..Default::default() }
}

async fn row(meta: &MemMeta, vhost: &str) -> Value {
    meta.get(kind::VHOST, vhost).await.unwrap().unwrap_or(Value::Null)
}

async fn queue(vh: &VHost, name: &str) {
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args: Default::default(), passive: false };
    vh.declare_queue(d).await.unwrap();
}

async fn send(vh: &VHost, to: &str) {
    let m = Message::new("", to, Properties { delivery_mode: Some(2), ..Default::default() }, Bytes::from_static(b"x"));
    vh.publish_to_queue(to, Arc::new(m), None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
}

#[tokio::test(start_paused = true)]
async fn of_two_nodes_that_make_a_vhost_at_once_one_does() {
    let meta = MemMeta::new();
    let (mut a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    let (one, other) = tokio::join!(a.make_vhost(named("shop"), Some(OPERATOR)), b.make_vhost(named("shop"), None));
    let ((_, one), (_, other)) = (one.unwrap(), other.unwrap());
    assert!(one != other, "one of them has made it: {one}, {other}");
    let row = row(&meta, "shop").await;
    assert_eq!(row["made_by"].as_str(), Some(if one { OPERATOR } else { "other" }), "by whom is what the one who made it said");
    assert!(row["made_at"].as_u64().is_some_and(|at| at > 0));
    let id = row["id"].as_str().map(String::from);
    assert!(id.as_ref().is_some_and(|id| id.len() == 23 && id.starts_with("vh_")), "{id:?}");
    a.follow().await;
    b.follow().await;
    assert_eq!((a.id("shop"), b.id("shop")), (id.clone(), id));
}

/// A node that hasn't heard of the latest changes keeps the id and what others have set, and never brings a deleted vhost back.
#[tokio::test(start_paused = true)]
async fn changing_a_vhost_goes_by_its_row() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    a.make_vhost(named("shop"), None).await.unwrap();
    b.follow().await;
    let id = row(&meta, "shop").await["id"].clone();
    a.change_vhost(&a.of("shop").unwrap(), |vh| vh.description = "set there".into()).await.unwrap();
    let of = b.of("shop").unwrap();
    b.change_vhost_limits(&of, |l| _ = l.insert("max-queues".into(), 7)).await.unwrap();
    let now = row(&meta, "shop").await;
    assert_eq!((&now["id"], &now["description"], &now["limits"]["max-queues"]), (&id, &json!("set there"), &json!(7)));
    a.delete_vhost("shop").await.unwrap();
    let e = b.change_vhost_limits(&of, |l| l.clear()).await.unwrap_err();
    assert_eq!((e.code, row(&meta, "shop").await), (NOT_FOUND, Value::Null));
}

/// A node that hasn't heard that a vhost was deleted and made anew writes nothing into the next one of its name, and takes nothing away.
#[tokio::test(start_paused = true)]
async fn what_is_written_into_a_vhost_never_lands_in_the_next_one_of_its_name() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    let may = |what: &str| Permission { configure: what.into(), write: what.into(), read: what.into() };
    let topic = |what: &str| TopicPermission { exchange: "amq.topic".into(), write: what.into(), read: what.into() };
    let policy = |max: u32| -> Policy { serde_json::from_value(json!({ "vhost": "shop", "name": "p", "pattern": ".*", "definition": { "max-length": max } })).unwrap() };
    a.put_user(User::new("ann", "x", vec![])).await.unwrap();
    for _ in 0..2 {
        // (The second time it's the next one, and only `a` knows.)
        if a.vhost_exists("shop") {
            a.delete_vhost("shop").await.unwrap();
        }
        let of = a.make_vhost(named("shop"), None).await.unwrap().0.of();
        a.set_permission(&of, "ann", may("new")).await.unwrap();
        a.set_topic_permission(&of, "ann", topic("new")).await.unwrap();
        a.put_policy(&of, policy(1), false).await.unwrap();
        a.put_policy(&of, policy(1), true).await.unwrap();
        a.put_parameter("c", &of, "n", json!("new")).await.unwrap();
        if b.of("shop").is_err() {
            b.follow().await;
        }
    }
    let old = b.of("shop").unwrap();
    assert_ne!(old, a.of("shop").unwrap());
    let rows = async || {
        let mut all = Vec::new();
        for (kind, key) in [(kind::VHOST, vec!["shop"]), (kind::PERMISSION, vec!["shop", "ann"]), (kind::TOPIC_PERMISSION, vec!["shop", "ann"]), (kind::POLICY, vec!["shop", "p"]), (kind::OPERATOR_POLICY, vec!["shop", "p"]), (kind::PARAMETER, vec!["c", "shop", "n"])] {
            all.push((kind, meta.get_versioned(kind, &mq_core::meta::key(&key)).await.unwrap().expect(kind)));
        }
        all
    };
    let before = rows().await;
    let gone = |what: &str, r: mq_core::error::Result<()>| assert_eq!(r.expect_err(what).code, NOT_FOUND, "{what}");
    gone("permission", b.set_permission(&old, "ann", may("old")).await);
    gone("no permission", b.clear_permission(&old, "ann").await);
    gone("topic permission", b.set_topic_permission(&old, "ann", topic("old")).await);
    gone("no topic permission", b.clear_topic_permission(&old, "ann", None).await);
    for operator in [false, true] {
        gone("policy", b.put_policy(&old, policy(2), operator).await);
        gone("no policy", b.delete_policy(&old, "p", operator).await.map(|_| ()));
    }
    gone("parameter", b.put_parameter("c", &old, "n", json!("old")).await);
    gone("no parameter", b.delete_parameter("c", &old, "n").await.map(|_| ()));
    gone("limits", b.change_vhost_limits(&old, |l| _ = l.insert("max-queues".into(), 1)).await);
    gone("deletion", b.delete_the_vhost("shop", old.id.as_deref()).await);
    assert_eq!(rows().await, before);
    // And it has looked at what's there now.
    assert_eq!((b.of("shop").unwrap(), b.permission("shop", "ann").map(|p| p.read)), (a.of("shop").unwrap(), Some("new".into())));
}

/// Rows from before there were ids get one, by whoever comes across them, and to a node that has the vhost open it stays the same.
#[tokio::test(start_paused = true)]
async fn vhosts_from_before_get_an_id_and_nobody_notices() {
    let meta = MemMeta::new();
    let old = |name: &str| json!({ "name": name, "description": "", "tags": [], "default_queue_type": null, "tracing": false, "limits": {} });
    for name in ["shop", "vh_named"] {
        meta.put(kind::VHOST, name, &old(name)).await.unwrap();
    }
    let mut a = Node::start(&meta).await;
    for name in ["shop", "vh_named"] {
        let row = row(&meta, name).await;
        assert!(row["id"].is_string(), "{name}");
        assert_eq!((&row["made_by"], &row["made_at"]), (&json!(OPERATOR), &Value::Null), "{name}");
    }
    // As on a node that had loaded it before that.
    let shop = a.vhost("shop").unwrap();
    queue(&shop, "jobs").await;
    send(&shop, "jobs").await;
    shop.info.write().id = None;
    let jobs = shop.queue("jobs").unwrap();
    a.apply_change(kind::VHOST, "shop").await.unwrap();
    assert!(a.id("shop").is_some());
    assert!(Arc::ptr_eq(&shop, &a.vhost("shop").unwrap()) && Arc::ptr_eq(&jobs, &shop.queue("jobs").unwrap()) && jobs.shared.messages() == 1);
    // A node of an earlier version makes one after that: it gets one id, whoever sees it first, and nobody knows whose it is.
    let mut b = Node::start(&meta).await;
    meta.put(kind::VHOST, "late", &old("late")).await.unwrap();
    tokio::join!(a.follow(), b.follow());
    a.follow().await;
    b.follow().await;
    let late = row(&meta, "late").await;
    assert_eq!(late["made_by"], Value::Null);
    assert!(late["id"].is_string());
    assert_eq!((a.id("late").as_deref(), b.id("late").as_deref()), (late["id"].as_str(), late["id"].as_str()));
}

/// A vhost is deleted and made again between two looks at the changes: it's another one, with nothing of the first. So it is on a node
/// that loads vhosts at once, and on one that waits until somebody comes.
#[tokio::test(start_paused = true)]
async fn a_vhost_made_again_is_another_one_on_every_node() {
    for idle in [0, 300_000] {
        let meta = MemMeta::new();
        let (a, mut b) = (Node::start(&meta).await, Node::start_with(&meta, idle).await);
        let may = || Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() };
        let (first, _) = a.make_vhost(named("shop"), None).await.unwrap();
        queue(&first, "jobs").await;
        queue(&first, "old").await;
        for user in ["ann", "guest"] {
            a.set_permission(&a.of("shop").unwrap(), user, may()).await.unwrap();
        }
        b.follow().await;
        let had = b.open_vhost("shop").await.unwrap();
        send(&had, "jobs").await;
        a.delete_vhost("shop").await.unwrap();
        let (second, new) = a.make_vhost(named("shop"), None).await.unwrap();
        assert!(new);
        queue(&second, "jobs").await;
        a.set_permission(&a.of("shop").unwrap(), "guest", may()).await.unwrap();
        // It takes long until b hears that ann's right is gone.
        *b.2.lock() = Some((kind::PERMISSION, key(&["shop", "ann"]), 60));
        let hears = async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let id = b.0.vhost_info("shop").and_then(|vh| vh.id);
            assert_eq!((id, b.0.permission("shop", "ann").is_some()), (a.id("shop"), false), "idle {idle}: ann had a right in the first one only");
            assert!(b.0.permission("shop", "guest").is_some());
        };
        let changes = meta.changes_since(b.1).await.unwrap().0;
        tokio::join!(b.0.apply_changes(changes), hears);
        let has = b.open_vhost("shop").await.unwrap();
        assert!(!Arc::ptr_eq(&had, &has));
        assert_eq!((b.id("shop"), has.queues().len()), (a.id("shop"), 1));
        let jobs = has.queue("jobs").unwrap();
        assert_eq!((jobs.shared.messages(), &jobs.meta.generation), (0, &second.queue("jobs").unwrap().meta.generation));
    }
}

/// A vhost is about to be let go of for want of clients when it's deleted, or is another one already. The one that was isn't put back.
#[tokio::test(start_paused = true)]
async fn a_vhost_that_goes_to_sleep_too_late_stays_gone() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start_with(&meta, 300_000).await);
    a.make_vhost(named("shop"), None).await.unwrap();
    b.follow().await;
    b.open_vhost("shop").await.unwrap();
    a.delete_vhost("shop").await.unwrap();
    // (b reads the row, which takes long, with the vhost's lock.)
    *b.2.lock() = Some((kind::VHOST, "shop".into(), 60));
    let sleeps = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        b.0.suspend_vhost("shop").await
    };
    let changes = meta.changes_since(b.1).await.unwrap().0;
    let (_, slept) = tokio::join!(b.0.apply_changes(changes), sleeps);
    assert!(!slept && b.vhost_info("shop").is_none());
}

/// Whoever asks for a vhost, or for its end, may not wait for it: it's done all the same.
#[tokio::test(start_paused = true)]
async fn nobody_has_to_wait_for_a_vhosts_making_or_end() {
    let meta = MemMeta::new();
    let a = Node::start(&meta).await;
    // (Each answer about a row takes 5 ms: the first, and the second.)
    assert!(tokio::time::timeout(Duration::from_millis(2), a.make_vhost(named("shop"), None)).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let shop = a.vhost("shop").unwrap();
    assert!(row(&meta, "shop").await["deleting"].is_null());
    queue(&shop, "jobs").await;
    assert!(tokio::time::timeout(Duration::from_millis(7), a.delete_vhost("shop")).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!((row(&meta, "shop").await, a.vhost_info("shop").is_none()), (Value::Null, true));
}

/// Whoever made a vhost came only half way: what the last one of that name has left behind may still be there. No node has it, and
/// after a while it's deleted.
#[tokio::test(start_paused = true)]
async fn a_vhost_that_is_half_made_is_nobodys() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    a.make_vhost(named("shop"), None).await.unwrap();
    let mut half = row(&meta, "shop").await;
    a.delete_vhost("shop").await.unwrap();
    b.follow().await;
    half["deleting"] = half["made_at"].clone();
    meta.put(kind::VHOST, "shop", &half).await.unwrap();
    meta.put(kind::PERMISSION, &key(&["shop", "ann"]), &json!({ "configure": "", "write": "", "read": ".*" })).await.unwrap();
    b.follow().await;
    let c = Node::start(&meta).await;
    assert!(b.vhost_info("shop").is_none() && c.vhost_info("shop").is_none());
    assert_eq!(a.make_vhost(named("shop"), None).await.err().unwrap().code, RESOURCE_LOCKED);
    tokio::time::sleep(Duration::from_secs(360)).await;
    assert_eq!((row(&meta, "shop").await, meta.list_vhost(kind::PERMISSION, "shop").await.unwrap().len()), (Value::Null, 0));
}

/// Rows that are still there when the vhost they were for is long gone (a client declared something at the last moment): the next one of
/// that name has none of them, and others keep theirs.
#[tokio::test(start_paused = true)]
async fn a_new_vhost_has_nothing_that_an_earlier_one_left_behind() {
    let meta = MemMeta::new();
    let a = Node::start(&meta).await;
    let rows = |vhost: &str| {
        let hook = json!({ "vhost": vhost, "name": "hook" });
        let queue = json!({ "vhost": vhost, "name": "jobs", "type": "classic", "durable": true, "auto_delete": false, "arguments": {} });
        [
            (kind::QUEUE, key(&[vhost, "jobs"]), queue),
            (kind::PERMISSION, key(&[vhost, "ann"]), json!({ "configure": "", "write": "", "read": ".*" })),
            (kind::PARAMETER, key(&["shovel", vhost, "s"]), json!({})),
            (kind::WEBHOOK, key(&[vhost, "hook"]), hook),
            (kind::TOKEN, format!("token of {vhost}"), json!({ "vhost": vhost, "user": "ann" })),
            (kind::STREAM_OFFSET, key(&[vhost, "s", "reader"]), json!({ "offset": 7 })),
            (kind::STREAM_PUBLISHER, key(&[vhost, "s", "writer"]), json!({ "sequence": 7 })),
            (kind::MQTT_RETAINED, key(&[vhost, "a/b"]), json!({ "vhost": vhost, "topic": "a/b" })),
        ]
    };
    let left = async |vhost: &str| {
        let mut n = 0;
        for (kind, key, _) in rows(vhost) {
            n += meta.get(kind, &key).await.unwrap().is_some() as usize;
        }
        n
    };
    for vhost in ["shop", "shop2"] {
        for (kind, key, row) in rows(vhost) {
            meta.put(kind, &key, &row).await.unwrap();
        }
    }
    a.make_vhost(named("shop"), None).await.unwrap();
    assert_eq!((left("shop").await, left("shop2").await), (0, 8));
    // Its own go with it.
    for (kind, key, row) in rows("shop") {
        meta.put(kind, &key, &row).await.unwrap();
    }
    a.delete_vhost("shop").await.unwrap();
    assert_eq!((left("shop").await, left("shop2").await), (0, 8));
}

/// While a vhost is being deleted nobody deletes, changes or makes it. If whoever does it is gone, another node ends it after a while.
#[tokio::test(start_paused = true)]
async fn a_deletion_that_is_cut_short_is_ended_by_another_node() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    let (shop, _) = a.make_vhost(named("shop"), None).await.unwrap();
    queue(&shop, "jobs").await;
    let mut marked = row(&meta, "shop").await;
    marked["deleting"] = mq_core::now_ms().into();
    meta.put(kind::VHOST, "shop", &marked).await.unwrap();
    b.follow().await;
    let codes = [a.delete_vhost("shop").await.unwrap_err().code, a.make_vhost(named("shop"), None).await.err().unwrap().code, b.change_vhost_limits(&a.of("shop").unwrap(), |l| l.clear()).await.unwrap_err().code];
    assert_eq!(codes, [RESOURCE_LOCKED; 3]);
    tokio::time::sleep(Duration::from_secs(240)).await;
    assert_eq!(row(&meta, "shop").await["id"], marked["id"], "it may still be at it");
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(row(&meta, "shop").await, Value::Null);
    assert!(meta.list_vhost(kind::QUEUE, "shop").await.unwrap().is_empty() && b.vhost("shop").is_none());
    assert!(a.make_vhost(named("shop"), None).await.unwrap().1);
    // A node that starts and finds one that was left long ago.
    let mut marked = row(&meta, "shop").await;
    marked["deleting"] = 1.into();
    meta.put(kind::VHOST, "shop", &marked).await.unwrap();
    drop((a, b));
    let c = Node::start(&meta).await;
    tokio::time::sleep(Duration::from_secs(360)).await;
    assert_eq!((row(&meta, "shop").await, c.vhost("shop").is_none()), (Value::Null, true));
}

/// A node stands still while it deletes a vhost, at a permission or among its delayed exchanges. Another one ends that, and makes the next
/// vhost of the name. When the first one goes on it takes nothing from it.
#[tokio::test(start_paused = true)]
async fn a_deletion_that_goes_on_late_leaves_the_next_vhost_alone() {
    let guests = key(&["shop", "guest"]);
    let later: Vec<String> = (0..8).map(|i| key(&["shop", &format!("later{i}")])).collect();
    for (kind, stands_at) in [(kind::PERMISSION, &guests), (kind::EXCHANGE, &later[0])] {
        let meta = MemMeta::new();
        let (a, b) = (Node::start(&meta).await, Node::start(&meta).await);
        let fill = async |on: &Node| {
            let (vh, new) = on.make_vhost(named("shop"), None).await.unwrap();
            assert!(new);
            on.set_permission(&on.of("shop").unwrap(), "guest", Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() }).await.unwrap();
            for i in 0..8 {
                let args = [("x-delayed-type", mq_core::FieldValue::from("fanout"))].into_iter().collect();
                vh.declare_exchange(&format!("later{i}"), "x-delayed-message", true, false, false, args, false).await.unwrap();
            }
        };
        let all = async || (row(&meta, "shop").await, meta.list_vhost(kind::EXCHANGE, "shop").await.unwrap(), meta.get(kind::PERMISSION, &guests).await.unwrap());
        fill(&a).await;
        // (The exchanges look at their rows too, at first.)
        tokio::time::sleep(Duration::from_secs(1)).await;
        *a.2.lock() = Some((kind, stands_at.clone(), 30));
        let next = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert!(a.2.lock().is_none(), "a has read it, and doesn't know yet");
            for (key, _) in meta.list_vhost(kind::EXCHANGE, "shop").await.unwrap() {
                meta.delete(kind::EXCHANGE, &key).await.unwrap();
            }
            for (kind, key) in [(kind::PERMISSION, &*guests), (kind::VHOST, "shop")] {
                meta.delete(kind, key).await.unwrap();
            }
            fill(&b).await;
            all().await
        };
        let (late, next) = tokio::join!(a.delete_vhost("shop"), next);
        assert_eq!(late.unwrap_err().code, RESOURCE_LOCKED);
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(all().await, next);
        assert!(next.1.len() == 8 && next.2.is_some());
    }
}

/// A deletion takes longer than anybody waits before they think that it was left. Whoever is at it says so all the time, and ends it.
#[tokio::test(start_paused = true)]
async fn a_long_deletion_is_left_to_who_began_it() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    let (shop, _) = a.make_vhost(named("shop"), None).await.unwrap();
    let args = [("x-delayed-type", mq_core::FieldValue::from("fanout"))].into_iter().collect();
    shop.declare_exchange("later", "x-delayed-message", true, false, false, args, false).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    *a.2.lock() = Some((kind::EXCHANGE, key(&["shop", "later"]), 400));
    let hears = async {
        for _ in 0..45 {
            b.follow().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    };
    let (ended, _) = tokio::join!(a.delete_vhost("shop"), hears);
    ended.unwrap();
    assert_eq!((row(&meta, "shop").await, b.vhost_info("shop").is_none()), (Value::Null, true));
}

/// AMQP takes any text for a name, also the character that separates the parts of the metadata's keys. Such names are known on every
/// node and after a restart, and one that begins like another vhost's rows isn't taken for that.
#[tokio::test(start_paused = true)]
async fn names_with_the_keys_separator_are_names_like_others() {
    let meta = MemMeta::new();
    let (a, mut b) = (Node::start(&meta).await, Node::start(&meta).await);
    let (odd, all) = ("a\u{1f}b", || Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() });
    let policy = |vhost: &str| -> Policy { serde_json::from_value(json!({ "vhost": vhost, "name": "p\u{1f}", "pattern": ".*", "definition": { "max-length": 7 } })).unwrap() };
    a.put_user(User::new("u\u{1e}s", "x", vec![])).await.unwrap();
    for vhost in ["a", odd] {
        let (vh, _) = a.make_vhost(named(vhost), None).await.unwrap();
        queue(&vh, "q\u{1f}q").await;
        vh.declare_exchange("x\u{1e}\u{1f}", "direct", true, false, false, Default::default(), false).await.unwrap();
        vh.bind("x\u{1e}\u{1f}", Dest::queue("q\u{1f}q"), "x\u{1f}y", Default::default(), None).await.unwrap();
        a.set_permission(&a.of(vhost).unwrap(), "u\u{1e}s", all()).await.unwrap();
        a.put_policy(&a.of(vhost).unwrap(), policy(vhost), false).await.unwrap();
        a.put_parameter("c", &a.of(vhost).unwrap(), "n\u{1f}", json!(1)).await.unwrap();
    }
    b.follow().await;
    let c = Node::start(&meta).await;
    let has = |n: &Node, vhost: &str| {
        let Some(vh) = n.vhost(vhost) else { return [false; 6] };
        let bound = vh.bindings().iter().any(|b| b.source == "x\u{1e}\u{1f}" && b.dest == Dest::queue("q\u{1f}q") && b.routing_key == "x\u{1f}y");
        let policy = n.policies.read().iter().any(|p| p.vhost == vhost && p.name == "p\u{1f}");
        [vh.queue("q\u{1f}q").is_some() && vh.queues().len() == 1, vh.exchange("x\u{1e}\u{1f}").is_some(), bound, n.permission(vhost, "u\u{1e}s").is_some(), policy, n.parameter("c", vhost, "n\u{1f}").is_some()]
    };
    for (node, n) in [("a", &a), ("b", &b), ("c", &c)] {
        assert_eq!((has(n, "a"), has(n, odd)), ([true; 6], [true; 6]), "{node}");
    }
    a.delete_vhost("a").await.unwrap();
    b.follow().await;
    let c = Node::start(&meta).await;
    for (node, n) in [("a", &a), ("b", &b), ("c", &c)] {
        assert_eq!((has(n, "a"), has(n, odd)), ([false; 6], [true; 6]), "{node}");
    }
    a.vhost(odd).unwrap().delete_queue("q\u{1f}q", false, false, None).await.unwrap();
    b.follow().await;
    assert!(b.vhost(odd).unwrap().queues().is_empty() && b.vhost(odd).unwrap().bindings().iter().all(|b| b.routing_key != "x\u{1f}y"));
}

/// What can be taken for an id is no name, and definitions carry no id, out or in.
#[tokio::test(start_paused = true)]
async fn an_id_is_no_name_and_definitions_have_none() {
    let meta = MemMeta::new();
    let a = Node::start(&meta).await;
    a.put_user(User::new("ann", "x", vec![])).await.unwrap();
    assert_eq!(a.make_vhost(named("vh_1"), Some(OPERATOR)).await.err().unwrap().code, PRECONDITION_FAILED);
    a.make_vhost(named("shop"), None).await.unwrap();
    let id = a.id("shop");
    let defs = a.export_definitions(None).await.unwrap();
    let shop = defs["vhosts"].as_array().unwrap().iter().find(|v| v["name"] == "shop").unwrap().as_object().unwrap().clone();
    assert!(!["id", "made_by", "made_at", "deleting"].iter().any(|f| shop.contains_key(*f)), "{shop:?}");
    let file = json!({
        "vhosts": [{ "name": "shop", "description": "from the file", "id": "vh_00000000000000000000", "made_by": "operator" }, { "name": "vh_2" }],
        "queues": [{ "vhost": "vh_2", "name": "q", "durable": true, "auto_delete": false, "arguments": {} }],
        "permissions": [{ "vhost": "vh_2", "user": "ann", "configure": "", "write": "", "read": "" }],
    });
    let report = a.import_definitions(&file, None).await.unwrap();
    assert_eq!(report.skipped.iter().map(|s| (&*s.kind, &*s.name)).collect::<Vec<_>>(), [("vhost", "vh_2")]);
    let now = row(&meta, "shop").await;
    assert_eq!((now["id"].as_str(), &now["made_by"], &now["description"]), (id.as_deref(), &json!("other"), &json!("from the file")));
    assert!(a.vhost("vh_2").is_none() && a.permission("vh_2", "ann").is_none());
    assert_eq!(a.import_definitions(&json!({}), Some("vh_2")).await.unwrap_err().code, PRECONDITION_FAILED);
}

/// A vhost is found by its id and by its name. What was kept under a name is meant for whoever has it now only if nobody but the operator
/// could make one so far, or if the operator made this one.
#[tokio::test(start_paused = true)]
async fn what_is_kept_by_name_is_not_for_a_strangers_vhost() {
    let meta = MemMeta::new();
    let (mut a, mut b) = (Node::start(&meta).await, Node::start_with(&meta, 300_000).await);
    a.make_vhost(named("before"), None).await.unwrap();
    assert!(a.kept_vhost("before").is_some());
    // (As the version before this one wrote it.)
    let set = async |vhost: &str, field: &str, to: Value| {
        let mut there = row(&meta, vhost).await;
        there[field] = to;
        meta.put(kind::VHOST, vhost, &there).await.unwrap();
    };
    set("before", "made_by", Value::Null).await;
    std::thread::sleep(Duration::from_millis(5));
    meta.put(kind::VHOST_IDS, "opened", &json!({ "at": mq_core::now_ms() })).await.unwrap();
    std::thread::sleep(Duration::from_millis(5));
    a.make_vhost(named("theirs"), None).await.unwrap();
    // (On a node whose clock is far behind.)
    set("theirs", "made_at", json!(1)).await;
    a.make_vhost(named("ours"), Some(OPERATOR)).await.unwrap();
    let ids = ["before", "theirs", "ours"].map(|n| a.id(n).unwrap());
    let kept = |n: &Node| ["before", "theirs", "ours"].map(|name| n.kept_vhost(name).is_some());
    // A node that hears of everything but the opening doesn't take in what may be a stranger's.
    *b.3.lock() = Some(kind::VHOST_IDS);
    b.follow().await;
    assert_eq!(kept(&b), [false, false, true]);
    assert!(b.find_vhost("theirs").is_none());
    *b.3.lock() = None;
    // (What failed is tried again a while later.)
    tokio::time::sleep(Duration::from_secs(5)).await;
    b.follow().await;
    a.follow().await;
    let c = Node::start(&meta).await;
    // (b has them asleep.)
    for n in [&a, &b, &c] {
        assert_eq!(kept(n), [true, false, true]);
        for (id, name) in ids.iter().zip(["before", "theirs", "ours"]) {
            for given in [id.as_str(), name] {
                assert_eq!(n.find_vhost(given).map(|v| v.name).as_deref(), Some(name));
            }
            assert_eq!(n.kept_vhost(id).map(|v| v.name).as_deref(), Some(name));
        }
        assert!(n.find_vhost("vh_00000000000000000000").is_none() && n.kept_vhost("nowhere").is_none());
    }
}

/// A node writes what somebody may do in a vhost, and hears late that it's written. Meanwhile the vhost was deleted, the next one of its name
/// made, and this node has heard of both. It doesn't keep what was for the one before.
#[tokio::test(start_paused = true)]
async fn what_was_written_late_is_not_for_the_next_vhost() {
    let meta = MemMeta::new();
    let (mut a, b) = (Node::start(&meta).await, Node::start(&meta).await);
    a.make_vhost(named("shop"), Some(OPERATOR)).await.unwrap();
    let old = a.of("shop").unwrap();
    for late in [kind::PERMISSION, kind::TOPIC_PERMISSION, kind::POLICY, kind::PARAMETER] {
        let name = if late == kind::PARAMETER { key(&["shovel", "shop", "ann"]) } else { key(&["shop", "ann"]) };
        *a.2.lock() = Some((late, format!("written {name}"), 5));
        let (writer, of) = (a.0.clone(), a.of("shop").unwrap());
        let writes = tokio::spawn(async move {
            let all = || ".*".to_string();
            match late {
                kind::PERMISSION => writer.set_permission(&of, "ann", Permission { configure: all(), write: all(), read: all() }).await,
                kind::TOPIC_PERMISSION => writer.set_topic_permission(&of, "ann", TopicPermission { exchange: "x".into(), write: all(), read: all() }).await,
                kind::POLICY => writer.put_policy(&of, Policy { vhost: "shop".into(), name: "ann".into(), pattern: all(), apply_to: "queues".into(), definition: json!({ "max-length": 1 }), priority: 0 }, false).await,
                _ => writer.put_parameter("shovel", &of, "ann", json!({})).await,
            }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(a.2.lock().is_none() && !writes.is_finished(), "{late}: it's written, and not answered");
        b.apply_changes(b.meta.changes_since(0).await.unwrap().0).await;
        b.delete_vhost("shop").await.unwrap();
        b.make_vhost(named("shop"), Some(OPERATOR)).await.unwrap();
        a.follow().await;
        writes.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let kept = (a.permission("shop", "ann").is_some(), a.topic_permissions().len(), a.export_definitions(None).await.unwrap()["policies"].as_array().map_or(0, |p| p.len()), a.parameters(None, None).len());
        assert_eq!(kept, (false, 0, 0, 0), "{late}");
    }
    assert!(a.id("shop") != old.id);
}

/// A deleted vhost's own user goes with it, and not the one that the next vhost of its name got meanwhile.
#[tokio::test(start_paused = true)]
async fn the_user_of_a_gone_vhost_is_that_one_only() {
    let meta = MemMeta::new();
    let a = Node::start(&meta).await;
    let (was, next) = (User::new("shop", "old", vec!["management".into()]), User::new("shop", "new", vec!["management".into()]));
    a.put_user(was.clone()).await.unwrap();
    a.put_user(next).await.unwrap();
    assert!(!a.delete_user_of_gone_vhost(&was).await.unwrap() && a.user("shop").is_some_and(|u| u.check_password("new")));
    a.put_user(was.clone()).await.unwrap();
    assert!(a.delete_user_of_gone_vhost(&was).await.unwrap() && a.user("shop").is_none());
    assert!(meta.get(kind::USER, "shop").await.unwrap().is_none());
}
