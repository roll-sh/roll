//! The index over a small real repo: build, incremental updates, every query.

use async_trait::async_trait;
use code_index::{Index, Look, Query, RepoIndex, SearchResult, Source, Update};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Files(Mutex<HashMap<String, Vec<u8>>>);

#[async_trait]
impl Source for Files {
    async fn read(&self, paths: &[&str]) -> anyhow::Result<Vec<Vec<u8>>> {
        assert!(paths.len() <= 16, "{paths:?}");
        let files = self.0.lock().unwrap();
        paths.iter().map(|p| files.get(*p).cloned().ok_or_else(|| anyhow::anyhow!("{p} isn't there"))).collect()
    }
}

/// A search of the index alone, to its end or its limit.
async fn search(r: &Arc<RepoIndex>, q: &Query, source: &dyn Source, path_ok: &(dyn Fn(&str) -> bool + Send + Sync)) -> anyhow::Result<SearchResult> {
    code_index::search(Some(r.snapshot()?), q, Look { path_ok, changed: &BTreeMap::new(), source, after: None, until: None }).await
}

fn repo() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/parse.rs", "pub fn parse_header(input: &str) -> Header {\n    let n = input.len();\n    Header { len: n }\n}\n\npub struct Header {\n    pub len: usize,\n}\n"),
        ("src/server.rs", "use crate::parse::parse_header;\n\npub fn handle(req: &str) {\n    let h = parse_header(req);\n    log_header(&h);\n}\n\nfn log_header(h: &Header) {}\n"),
        ("src/client.rs", "pub fn send(body: &str) {\n    let h = parse_header(body);\n    let again = parse_header(body);\n}\n"),
        ("tests/parse.rs", "#[test]\nfn parses() {\n    assert_eq!(parse_header(\"ab\").len, 2);\n}\n"),
        ("web/app.ts", "export function render(header: Header) {\n  return header.len;\n}\n"),
        ("README.md", "# Demo\n\nCall parse_header to parse a header.\n"),
        ("logo.png", "\u{0}\u{1}PNG"),
    ]
}

async fn build(dir: &std::path::Path) -> (Index, Files) {
    build_in(Index::open(dir).unwrap())
}

fn build_in(idx: Index) -> (Index, Files) {
    let files = Files(Mutex::new(repo().into_iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect()));
    let r = idx.repo("repo_1").unwrap();
    let updates: Vec<Update> = repo().into_iter().map(|(p, c)| Update { path: p.into(), content: Some(c.as_bytes().to_vec()) }).collect();
    r.apply("cs_1", &updates).unwrap();
    (idx, files)
}

#[tokio::test]
async fn queries() {
    let dir = tempfile::tempdir().unwrap();
    let (idx, _) = build(dir.path()).await;
    let r = idx.repo("repo_1").unwrap();
    assert_eq!(r.head().unwrap().as_deref(), Some("cs_1"));
    let st = r.stats().unwrap();
    assert_eq!(st.files, 6, "the PNG isn't indexed");
    assert!(st.symbols >= 5 && st.trigrams > 100);

    let d = r.definitions("parse_header", 10).unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].path.as_str(), d[0].line, d[0].kind.as_str()), ("src/parse.rs", 1, "function"));
    assert_eq!(r.definitions("Header", 10).unwrap()[0].kind, "type");

    let refs = r.references("parse_header", 10).unwrap();
    let paths: Vec<&str> = refs.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(refs[0].path, "src/client.rs", "most uses first: {refs:?}");
    assert_eq!(refs[0].lines, vec![2, 3]);
    for p in ["src/server.rs", "tests/parse.rs", "README.md", "src/parse.rs"] {
        assert!(paths.contains(&p), "{p}: {paths:?}");
    }
    assert_eq!(r.reference_count("parse_header").unwrap(), 5);

    let callers = r.callers_of(&["parse_header".into()], &["src/parse.rs".into()], 10).unwrap();
    assert_eq!(callers[0].0, "parse_header");
    assert!(!callers[0].1.iter().any(|h| h.path == "src/parse.rs"));

    let tests = r.related_tests(&["src/parse.rs".into()], &["parse_header".into()], 5).unwrap();
    assert_eq!(tests, vec!["tests/parse.rs"]);

    let sim = r.similar("pub fn parse_header(input: &str) -> Header {\n    let n = input.len();", &["src/parse.rs".into()], 3).unwrap();
    assert!(!sim.is_empty());
    assert!(sim.iter().all(|(p, s)| p != "src/parse.rs" && *s > 0.0 && *s <= 1.0));
    assert!(r.similar("ab", &[], 3).unwrap().is_empty());

    // Literal search (case-insensitive by default), confirmed on content.
    let all = |_: &str| true;
    let none = Files(Mutex::default());
    let q = Query { text: "PARSE_HEADER(".into(), regex: false, case_sensitive: false, limit: 50, context: 0 };
    // Every text is in the index: nothing is read.
    let res = search(&r, &q, &none, &all).await.unwrap();
    assert_eq!((res.truncated, &res.next), (false, &None));
    let hits: Vec<(String, u64)> = res.matches.iter().map(|m| (m.path.clone(), m.line)).collect();
    assert!(hits.contains(&("src/client.rs".into(), 2)) && hits.contains(&("src/client.rs".into(), 3)));
    assert!(hits.contains(&("src/parse.rs".into(), 1)));
    assert!(!hits.iter().any(|(p, _)| p == "web/app.ts"));
    assert_eq!(res.head.as_deref(), Some("cs_1"));
    // Case-sensitive misses the upper-case query.
    let cs = Query { case_sensitive: true, ..q.clone() };
    assert!(search(&r, &cs, &none, &all).await.unwrap().matches.is_empty());
    // Regex, with a path filter.
    let re = Query { text: r"fn\s+\w+_header".into(), regex: true, case_sensitive: true, limit: 50, context: 0 };
    let only_src = |p: &str| p.starts_with("src/");
    let res = search(&r, &re, &none, &only_src).await.unwrap();
    let hits: Vec<&str> = res.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(hits, ["src/parse.rs", "src/server.rs"]);
    // A regex without literals scans everything; a limit truncates.
    let any = Query { text: r"\w+".into(), regex: true, case_sensitive: false, limit: 3, context: 0 };
    let res = search(&r, &any, &none, &all).await.unwrap();
    assert_eq!(res.matches.len(), 3);
    assert!(res.truncated);
    assert!(search(&r, &Query { text: "(".into(), regex: true, case_sensitive: false, limit: 3, context: 0 }, &none, &all).await.is_err());
    assert_eq!(r.paths().unwrap().len(), 6);
}

#[tokio::test]
async fn incremental_updates_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let (idx, _) = build(dir.path()).await;
    let r = idx.repo("repo_1").unwrap();
    let before = r.stats().unwrap();
    // Rename the function in parse.rs, delete client.rs, add a new caller.
    let parse2 = "pub fn read_header(input: &str) -> Header {\n    Header { len: input.len() }\n}\n";
    let new = "fn main() { read_header(\"x\"); }\n";
    r.apply(
        "cs_2",
        &[
            Update { path: "src/parse.rs".into(), content: Some(parse2.as_bytes().to_vec()) },
            Update { path: "src/client.rs".into(), content: None },
            Update { path: "src/main.rs".into(), content: Some(new.as_bytes().to_vec()) },
        ],
    )
    .unwrap();
    assert_eq!(r.head().unwrap().as_deref(), Some("cs_2"));
    assert!(r.definitions("parse_header", 5).unwrap().is_empty());
    assert_eq!(r.definitions("read_header", 5).unwrap()[0].path, "src/parse.rs");
    let refs: Vec<String> = r.references("read_header", 10).unwrap().into_iter().map(|h| h.path).collect();
    assert_eq!(refs.len(), 2);
    assert!(refs.contains(&"src/main.rs".to_string()));
    assert!(!r.references("parse_header", 10).unwrap().iter().any(|h| h.path == "src/client.rs"));
    let q = Query { text: "read_header".into(), regex: false, case_sensitive: true, limit: 10, context: 0 };
    let res = search(&r, &q, &Files(Mutex::default()), &|_: &str| true).await.unwrap();
    assert_eq!(res.matches.len(), 2);
    // Deleting a file removes its trigram postings too.
    let after = r.stats().unwrap();
    assert_eq!(after.files, before.files);
    let again = Query { text: "again".into(), regex: false, case_sensitive: false, limit: 1, context: 0 };
    let res = search(&r, &again, &Files(Mutex::default()), &|_: &str| true).await.unwrap();
    assert_eq!(res.files_scanned, 0, "client.rs's trigrams are gone");
    // And its text: one a file, for the files there are.
    assert_eq!(after.texts, after.files);
    let kept: i64 = rusqlite::Connection::open(dir.path().join("repo_1.db")).unwrap().query_row("SELECT SUM(length(body)) FROM texts", [], |r| r.get(0)).unwrap();
    assert_eq!(after.text_bytes, kept as u64);
    // Also when a version of roll that knows no texts removes a file.
    rusqlite::Connection::open(dir.path().join("repo_1.db")).unwrap().execute("DELETE FROM files WHERE path = 'README.md'", []).unwrap();
    let left = r.stats().unwrap();
    assert_eq!((left.files, left.texts), (after.files - 1, after.texts - 1));
    // Persisted, and reopened by another Index.
    drop(r);
    let idx2 = Index::open(dir.path()).unwrap();
    assert_eq!(idx2.repo("repo_1").unwrap().head().unwrap().as_deref(), Some("cs_2"));
    idx2.repo("repo_1").unwrap().clear().unwrap();
    assert_eq!(idx2.repo("repo_1").unwrap().stats().unwrap().files, 0);
    idx.remove("repo_1");
    assert!(!dir.path().join("repo_1.db").exists());
    assert!(idx.repo("../x").is_err());
}

/// An update in steps is seen once it's all there, with its head. One that ends before changes nothing.
#[tokio::test]
async fn an_update_in_steps_is_seen_whole() {
    let dir = tempfile::tempdir().unwrap();
    let (idx, _) = build(dir.path()).await;
    let r = idx.repo("repo_1").unwrap();
    let file = |path: &str, text: Option<&str>| [Update { path: path.into(), content: text.map(|t| t.as_bytes().to_vec()) }];
    let found = async |q: &str| {
        let q = Query { text: q.into(), regex: false, case_sensitive: true, limit: 10, context: 0 };
        let res = search(&r, &q, &Files(Mutex::default()), &|_: &str| true).await.unwrap();
        (res.head.unwrap(), res.matches.into_iter().map(|m| m.path).collect::<Vec<_>>())
    };
    let (before, whole) = (r.stats().unwrap(), found("fn send").await);
    assert_eq!(whole, ("cs_1".to_string(), vec!["src/client.rs".to_string()]));
    let steps = || r.catch_up("cs_1").unwrap().write(&file("src/client.rs", None)).unwrap().write(&file("src/new.rs", Some("fn brand_new() {}\n"))).unwrap();
    let under_way = steps();
    assert_eq!(found("fn send").await, whole);
    assert!(found("brand_new").await.1.is_empty());
    drop(under_way);
    let after = r.stats().unwrap();
    assert_eq!((found("fn send").await, after.files, after.text_bytes), (whole, before.files, before.text_bytes));
    assert!(r.catch_up("cs_0").is_err(), "the index isn't at the head it would go on from");
    steps().finish("cs_2", &file("src/last.rs", Some("fn brand_new_too() {}\n"))).unwrap();
    assert_eq!(found("brand_new").await, ("cs_2".to_string(), vec!["src/last.rs".to_string(), "src/new.rs".to_string()]));
    assert!(found("fn send").await.1.is_empty());
}

/// A search with no time left, or a small limit, stops, says so, and goes on from there: in all it
/// finds what one search to the end finds. With the texts in the index, and with no room for them.
#[tokio::test]
async fn a_search_goes_on_where_it_stopped() {
    let all = |_: &str| true;
    let q = Query { text: "header".into(), regex: false, case_sensitive: false, limit: 50, context: 1 };
    // As another revision has them: one file changed, one gone, one new.
    let changed = BTreeMap::from([("src/parse.rs".to_string(), true), ("src/client.rs".to_string(), false), ("src/z.rs".to_string(), true)]);
    for room in [code_index::TEXT_ROOM, 0] {
        let dir = tempfile::tempdir().unwrap();
        let (idx, files) = build_in(Index::open(dir.path()).unwrap().text_room(room));
        let r = idx.repo("repo_1").unwrap();
        assert_eq!(r.stats().unwrap().texts, if room == 0 { 0 } else { 6 });
        files.0.lock().unwrap().extend([("src/parse.rs".to_string(), b"no such word\n// a header\n".to_vec()), ("src/z.rs".to_string(), b"the last header\n".to_vec())]);
        let look = || Look { path_ok: &all, changed: &changed, source: &files, after: None, until: None };
        let whole = code_index::search(Some(r.snapshot().unwrap()), &q, look()).await.unwrap();
        assert!(!whole.truncated && whole.matches.len() > 6, "{whole:?}");
        assert!(whole.matches.is_sorted_by_key(|m| (m.path.clone(), m.line)));
        assert!(!whole.matches.iter().any(|m| m.path == "src/client.rs"));
        assert_eq!(whole.matches.iter().filter(|m| m.path == "src/parse.rs").map(|m| m.line).collect::<Vec<_>>(), [2]);
        for (limit, until) in [(50, Some(Instant::now())), (1, None), (2, None)] {
            let q = Query { limit, ..q.clone() };
            let (mut found, mut after) = (Vec::new(), None::<String>);
            for _ in 0..50 {
                let part = code_index::search(Some(r.snapshot().unwrap()), &q, Look { after: after.as_deref(), until, ..look() }).await.unwrap();
                assert_eq!(part.truncated, part.next.is_some());
                found.extend(part.matches);
                after = part.next;
                if after.is_none() {
                    break;
                }
            }
            assert_eq!(found, whole.matches, "{limit} at a time, until {until:?}");
        }
        assert!(code_index::search(None, &q, Look { after: Some("src/parse.rs"), ..look() }).await.is_err(), "not an answer's next");
    }
}

#[tokio::test]
async fn an_index_of_another_format_is_built_again() {
    let dir = tempfile::tempdir().unwrap();
    drop(build(dir.path()).await);
    let head = || Index::open(dir.path()).unwrap().repo("repo_1").unwrap().head().unwrap();
    assert!(head().is_some());
    rusqlite::Connection::open(dir.path().join("repo_1.db")).unwrap().pragma_update(None, "user_version", 0).unwrap();
    assert_eq!(head(), None);
}

/// An index copied to a file while an update is under way is the index as it was before, and takes its
/// place on another server, also where an empty one is open already. Reads under way there end as they
/// began, and no file is left beside it.
#[tokio::test]
async fn an_index_is_copied_and_taken_over() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (idx, _) = build(here.path()).await;
    let r = idx.repo("repo_1").unwrap();
    r.set_built(7).unwrap();
    let q = Query { text: "fn send".into(), regex: false, case_sensitive: true, limit: 10, context: 0 };
    let update = |head: &str| {
        let gone = [Update { path: "src/client.rs".into(), content: None }];
        r.catch_up("cs_1").unwrap().write(&gone).unwrap().finish(head, &[]).unwrap();
    };
    let mut landed = false;
    let copied = idx
        .copy("repo_1", |_| {
            if !std::mem::replace(&mut landed, true) {
                update("cs_2");
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(copied.head, "cs_1");
    let names = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();

    let other = Index::open(there.path()).unwrap();
    let empty = other.repo("repo_1").unwrap();
    let before = empty.snapshot().unwrap();
    let file = other.beside("repo_1").unwrap();
    std::fs::copy(copied.file.path(), file.path()).unwrap();
    assert!(other.check(&file, "cs_2").is_err(), "it's at another head");
    other.check(&file, "cs_1").unwrap();
    let taken = other.put("repo_1", other.open_beside(file).unwrap()).unwrap();
    assert_eq!((taken.head().unwrap().as_deref(), taken.built().unwrap()), (Some("cs_1"), Some(7)));
    assert_eq!(before.head(), None);
    drop((before, empty));
    let found = search(&other.repo("repo_1").unwrap(), &q, &Files(Mutex::default()), &|_: &str| true).await.unwrap();
    assert_eq!(found.matches.len(), 1);
    taken.catch_up("cs_1").unwrap().finish("cs_3", &[]).unwrap();
    assert_eq!(other.repo("repo_1").unwrap().head().unwrap().as_deref(), Some("cs_3"));
    assert!(!there.path().join("repo_1.db").exists() && names(there.path()).iter().filter(|n| n.ends_with(".db")).count() == 1);

    // What isn't put in place goes, and so does everything of a repo that's removed.
    drop((copied, other.open_beside(other.beside("repo_1").unwrap()).unwrap()));
    assert!(names(here.path()).iter().all(|n| n.starts_with("repo_1.db")));
    assert_eq!(other.on_disk(), ["repo_1"]);
    other.remove("repo_1");
    assert!(names(there.path()).is_empty());
}

/// A file from elsewhere is only taken as an index when it's one: nothing more in it, and written as
/// this version writes them.
#[tokio::test]
async fn only_an_index_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let (idx, _) = build(dir.path()).await;
    for change in [
        "CREATE TABLE more (a)",
        "CREATE TRIGGER more AFTER INSERT ON files BEGIN DELETE FROM files; END",
        "DROP TRIGGER texts_go",
        "PRAGMA user_version = 1",
        "DELETE FROM meta",
    ] {
        let copied = idx.copy("repo_1", |_| Ok(())).unwrap().unwrap();
        idx.check(&copied.file, "cs_1").unwrap();
        let c = rusqlite::Connection::open(copied.file.path()).unwrap();
        c.execute_batch(change).unwrap();
        c.close().unwrap();
        assert!(idx.check(&copied.file, "cs_1").is_err(), "{change}");
    }
    let file = idx.beside("repo_1").unwrap();
    std::fs::write(file.path(), vec![7; 8192]).unwrap();
    assert!(code_index::damaged(&idx.check(&file, "cs_1").unwrap_err()));
    assert!(!code_index::damaged(&anyhow::anyhow!("storage didn't answer")));
}

/// What an index holds for some files, as one number. When it changes, so must [`code_index::FORMAT`]:
/// otherwise servers go on taking over indexes made the old way.
#[tokio::test]
async fn what_an_index_holds_is_its_formats() {
    let dir = tempfile::tempdir().unwrap();
    let r = Index::open(dir.path()).unwrap().repo("repo_1").unwrap();
    let texts = [
        ("a.rs", "pub struct One;\nimpl One {\n    pub fn two(&self) -> usize { three() }\n}\nconst FOUR: u8 = 4;\n"),
        ("b.ts", "export class Five {}\nexport const six = () => seven(6);\ninterface Eight { nine: string }\n"),
        ("c_test.py", "class Ten:\n    def eleven(self):\n        return twelve()\n"),
        ("d.go", "package d\n\nfunc Thirteen() int { return fourteen() }\ntype Fifteen struct{}\n"),
        ("e.java", "public class Sixteen {\n  int seventeen() { return 17; }\n}\n"),
        ("f.c", "int eighteen(int x) {\n  return nineteen(x);\n}\n"),
        ("g.rb", "class Twenty\n  def more\n    other\n  end\nend\n"),
        ("h.php", "<?php\nfunction last_one($a) { return $a; }\n"),
        ("README.md", "# Words\n\nSome words, and One.\n"),
        ("vendor/x.js", "function skipped() {}\n"),
        ("long.js", &"x".repeat(5000)),
    ];
    let files: Vec<Update> = texts.iter().map(|(p, t)| Update { path: p.to_string(), content: Some(t.as_bytes().to_vec()) }).collect();
    r.apply("cs_1", &files).unwrap();
    let c = rusqlite::Connection::open(dir.path().join("repo_1.db")).unwrap();
    let mut held = String::new();
    for rows in [
        "SELECT name || ' ' || coalesce(sql, '') FROM sqlite_schema ORDER BY name",
        "SELECT path || ' ' || coalesce(lang, '') || ' ' || size || ' ' || test || ' ' || tri_count FROM files ORDER BY path",
        "SELECT f.path || ' ' || s.name || ' ' || s.line || ' ' || s.kind FROM symbols s JOIN files f ON f.id = s.file ORDER BY 1",
        "SELECT f.path || ' ' || r.name || ' ' || r.count || ' ' || r.lines FROM refs r JOIN files f ON f.id = r.file ORDER BY 1",
        "SELECT f.path || ' ' || t.t FROM tri t JOIN files f ON f.id = t.file ORDER BY f.path, t.t",
        "SELECT f.path || ' ' || t.size FROM texts t JOIN files f ON f.id = t.file ORDER BY f.path",
    ] {
        let mut st = c.prepare(rows).unwrap();
        for row in st.query_map([], |r| r.get::<_, String>(0)).unwrap() {
            held.push_str(&(row.unwrap() + "\n"));
        }
    }
    // FNV-1a: the same everywhere, and no dependency of its own.
    let sum = held.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    assert_eq!((code_index::FORMAT, sum), (2, 3_455_285_390_066_337_717), "an index holds something else now: raise FORMAT, and put both numbers here\n{held}");
}
