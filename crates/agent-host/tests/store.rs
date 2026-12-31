//! The entity store: newest seq per record, tombstones, receipts, reopening, starting as a copy.

use agent_host::store::{Receipt, Store};
use agent_proto::*;

fn project(id: &str, name: &str) -> Entity {
    Entity::Project(Project {
        clone_status: None,
        id: ProjectId(id.into()),
        name: name.into(),
        path: format!("/src/{name}"),
        repo: None,
        git: None,
        settings: ProjectSettings::default(),
        pull: None,
        logo: None,
        created_at: 1,
        updated_at: 1,
    })
}

#[test]
fn records_appear_once_at_their_newest_seq() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("agent.db")).unwrap();
    let mut seen = Vec::new();
    store.put(vec![project("prj_a", "a"), project("prj_b", "b")], |s| seen.extend(s.iter().map(|s| s.seq))).unwrap();
    assert_eq!(seen, vec![1, 2]);
    store.put(vec![project("prj_a", "a2")], |_| {}).unwrap();

    let all = store.since(0, 100).unwrap();
    assert_eq!(all.iter().map(|s| (s.seq, s.entity.id().to_string())).collect::<Vec<_>>(), vec![
        (2, "prj_b".to_string()),
        (3, "prj_a".to_string())
    ]);
    let Entity::Project(p) = &all[1].entity else { panic!() };
    assert_eq!(p.name, "a2");
    assert_eq!(store.since(2, 100).unwrap().len(), 1);
    assert_eq!(store.since(0, 1).unwrap().len(), 1);
    assert_eq!(store.last_seq().unwrap(), 3);
}

#[test]
fn tombstones_replace_records_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("agent.db")).unwrap();
    store.put(vec![project("prj_a", "a")], |_| {}).unwrap();
    store
        .put(vec![Entity::Removed(Removed { entity: EntityKind::Project, id: "prj_a".into(), thread: None })], |_| {})
        .unwrap();
    assert!(store.get(EntityKind::Project, "prj_a").unwrap().is_none());
    assert!(store.list(EntityKind::Project).unwrap().is_empty());
    let all = store.since(0, 10).unwrap();
    assert_eq!(all.len(), 1);
    assert!(matches!(all[0].entity, Entity::Removed(_)));
}

#[test]
fn survives_reopen_with_receipts_and_thread_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let thread = ThreadId("thr_x".into());
    {
        let store = Store::open(&path).unwrap();
        store.put(vec![project("prj_a", "a")], |_| {}).unwrap();
        assert_eq!(store.begin_command("owner", "cmd-1", 10).unwrap(), Receipt::New);
        store.finish_command("owner", "cmd-1", &Reply::Created { id: "prj_a".into() }).unwrap();
        // Started, and the daemon stops before it finishes.
        assert_eq!(store.begin_command("owner", "cmd-cut", 10).unwrap(), Receipt::New);
        store.put_thread_state(&thread, &serde_json::json!({"native": "abc"})).unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.last_seq().unwrap(), 1);
    store.put(vec![project("prj_b", "b")], |_| {}).unwrap();
    assert_eq!(store.last_seq().unwrap(), 2);
    assert_eq!(store.begin_command("owner", "cmd-1", 12).unwrap(), Receipt::Done(Box::new(Reply::Created { id: "prj_a".into() })));
    assert_eq!(store.begin_command("owner", "cmd-cut", 12).unwrap(), Receipt::Interrupted);
    // Ids are per sender: another sender's cmd-1 is its own.
    assert_eq!(store.begin_command("agent:bot", "cmd-1", 12).unwrap(), Receipt::New);
    store.forget_command("agent:bot", "cmd-1").unwrap();
    assert_eq!(store.begin_command("agent:bot", "cmd-1", 12).unwrap(), Receipt::New, "forgotten: it runs again");

    let state: serde_json::Value = store.thread_state(&thread).unwrap().unwrap();
    assert_eq!(state["native"], "abc");
    assert_eq!(store.prune_receipts(11).unwrap(), 2);
    assert_eq!(store.begin_command("owner", "cmd-1", 13).unwrap(), Receipt::New);
}

/// A database from before records were compressed: it opens with every record as it was, a start finds
/// what still runs, and the file shrinks by itself, again when threads are deleted.
#[test]
fn an_older_database_shrinks_and_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let node = |i: usize| {
        let output: String = (0..800).map(|line| format!("test module_{}::case_{line} ... ok in {} ms\n", i % 7, (i * line) % 97)).collect();
        Entity::Node(Node {
            id: NodeId(format!("nod_{i}")),
            thread: ThreadId("thr_x".into()),
            run: RunId("run_x".into()),
            parent: None,
            ordinal: i as u32,
            status: if i == 7 { NodeStatus::Running } else { NodeStatus::Completed },
            started_at: 1,
            completed_at: None,
            body: NodeBody::Tool(ToolCall {
                name: "Bash".into(),
                kind: ToolKind::Command,
                title: "cargo test".into(),
                input: serde_json::json!({ "command": "cargo test" }),
                output: Some(output),
                exit_code: Some(0),
                files: vec![],
            }),
        })
    };
    let nodes: Vec<Entity> = (1..=400).map(node).collect();
    {
        let mut db = rusqlite::Connection::open(&path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        for sql in [
            "CREATE TABLE entities (kind TEXT NOT NULL, id TEXT NOT NULL, thread TEXT, removed INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL, json TEXT NOT NULL, PRIMARY KEY (kind, id))",
            "CREATE UNIQUE INDEX entities_seq ON entities (seq)",
            "CREATE INDEX entities_thread ON entities (thread, kind)",
            "CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL)",
            "INSERT INTO counters (name, value) VALUES ('seq', 400)",
            "CREATE TABLE thread_state (thread TEXT PRIMARY KEY, json TEXT NOT NULL)",
            "CREATE TABLE receipts (sender TEXT NOT NULL, id TEXT NOT NULL, reply TEXT, at INTEGER NOT NULL, PRIMARY KEY (sender, id))",
            "CREATE TABLE settings (key TEXT PRIMARY KEY, json TEXT NOT NULL)",
        ] {
            db.execute(sql, []).unwrap();
        }
        let tx = db.transaction().unwrap();
        for (i, n) in nodes.iter().enumerate() {
            tx.execute(
                "INSERT INTO entities (kind, id, thread, seq, json) VALUES ('node', ?1, 'thr_x', ?2, ?3)",
                rusqlite::params![n.id(), i as i64 + 1, serde_json::to_string(n).unwrap()],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        db.pragma_update(None, "user_version", 3).unwrap();
    }
    let size = || std::fs::metadata(&path).unwrap().len();
    let tidied = |store: &Store| {
        for _ in 0..100_000 {
            if !store.tidy().unwrap() {
                return;
            }
        }
        panic!("tidying never ends");
    };
    let before = size();

    let store = Store::open(&path).unwrap();
    let same = |store: &Store| {
        let all = store.since(0, 1000).unwrap();
        assert!(all.iter().map(|s| s.seq).eq(1..=400));
        assert!(all.iter().map(|s| &s.entity).eq(nodes.iter()));
    };
    same(&store);
    assert_eq!(store.open_nodes().unwrap(), vec![nodes[6].clone()]);
    tidied(&store);
    same(&store);
    drop(store);
    let small = size();
    assert!(small < before / 2, "{before} bytes, then {small}");

    let store = Store::open(&path).unwrap();
    same(&store);
    let removed = |n: &Entity| Entity::Removed(Removed { entity: EntityKind::Node, id: n.id().into(), thread: n.thread().cloned() });
    store.put(nodes.iter().map(removed).collect(), |_| {}).unwrap();
    assert!(store.open_nodes().unwrap().is_empty());
    tidied(&store);
    drop(store);
    assert!(size() < small * 3 / 4, "{small} bytes, then {}", size());
}

/// A sandbox made as a copy of another starts on that one's disk (docs/code/agents.md, "Copies").
#[test]
fn a_copied_machine_keeps_the_projects_and_nothing_of_the_other_machine() {
    let home = tempfile::tempdir().unwrap();
    let mut config = agent_host::config::Config::load_from(home.path().to_path_buf()).unwrap();
    let sign_ins = || {
        for dir in ["gateway", "pool"] {
            std::fs::create_dir_all(home.path().join(dir)).unwrap();
            std::fs::write(home.path().join(dir).join("sign-in"), "secret").unwrap();
        }
    };
    let kept = || ["gateway", "pool"].iter().any(|d| home.path().join(d).exists());
    let projects = |store: &Store| -> Vec<(String, String)> {
        let list = store.list(EntityKind::Project).unwrap().into_iter();
        list.map(|e| match e {
            Entity::Project(p) => (p.id.0, p.path),
            e => panic!("{e:?}"),
        })
        .collect()
    };
    let thread = ThreadId("thr_x".into());
    sign_ins();
    {
        let store = Store::open(&config.db_path()).unwrap();
        store.put(vec![project("prj_a", "a")], |_| {}).unwrap();
        store.begin_command("owner", "cmd-1", 10).unwrap();
        store.put_thread_state(&thread, &serde_json::json!({"native": "abc"})).unwrap();
        store.put_setting("seal_key", &"the-other-machines-private-key").unwrap();
        // Its own machine: nothing goes.
        agent_host::copied::settle(&config, &store).unwrap();
        assert_eq!(projects(&store)[0].0, "prj_a");
        assert!(kept());
    }

    config.copy = Some("mch_copy".into());
    let first = {
        let store = Store::open(&config.db_path()).unwrap();
        agent_host::copied::settle(&config, &store).unwrap();
        let now = projects(&store);
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].1, "/src/a");
        assert_ne!(now[0].0, "prj_a", "the other machine still has that project");
        assert!(store.thread_state::<serde_json::Value>(&thread).unwrap().is_none());
        assert!(store.setting::<String>("seal_key").unwrap().is_none());
        assert_eq!(store.begin_command("owner", "cmd-1", 11).unwrap(), Receipt::New);
        assert!(!kept());
        // Not left behind in the file either.
        for f in ["agent.db", "agent.db-wal"] {
            let bytes = std::fs::read(home.path().join(f)).unwrap_or_default();
            assert!(!bytes.windows(30).any(|w| w == b"the-other-machines-private-key"), "{f}");
        }
        now
    };

    // Once: what it does from then on is its own, sign-ins too.
    sign_ins();
    let store = Store::open(&config.db_path()).unwrap();
    store.put_setting("seal_key", &"its-own").unwrap();
    agent_host::copied::settle(&config, &store).unwrap();
    assert_eq!(projects(&store), first);
    assert_eq!(store.setting::<String>("seal_key").unwrap().as_deref(), Some("its-own"));
    assert!(kept());

    // A copy of the copy is another machine again.
    config.copy = Some("mch_copy_of_copy".into());
    agent_host::copied::settle(&config, &store).unwrap();
    assert_ne!(projects(&store), first);
    assert!(!kept());
}
