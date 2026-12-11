//! The smart HTTP client against the server: push, ls-refs, fetch (full, incremental,
//! shallow, filtered) and rejected pushes.

mod common;

use code_git::{Client, FetchArgs, Filter, Kind, Object, ObjectId, RefUpdate};
use common::{Mem, serve};

fn tree(entries: &[(&str, &str, ObjectId)]) -> Object {
    let mut data = Vec::new();
    for (mode, name, id) in entries {
        data.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        data.extend_from_slice(&id.0);
    }
    Object::new(Kind::Tree, data)
}

fn commit(tree: ObjectId, parents: &[ObjectId], msg: &str, t: i64) -> Object {
    let mut s = format!("tree {tree}\n");
    for p in parents {
        s.push_str(&format!("parent {p}\n"));
    }
    s.push_str(&format!("author A <a@x> {t} +0000\ncommitter A <a@x> {t} +0000\n\n{msg}\n"));
    Object::new(Kind::Commit, s)
}

/// A chain of commits, each changing `n.txt`; returns all objects and the commit ids.
fn history(n: usize) -> (Vec<Object>, Vec<ObjectId>) {
    let shared = Object::new(Kind::Blob, vec![b'x'; 50_000]);
    let mut objects = vec![shared.clone()];
    let mut commits = Vec::new();
    for i in 0..n {
        let blob = Object::new(Kind::Blob, format!("{i}\n"));
        let t = tree(&[("100644", "n.txt", blob.id), ("100644", "shared.bin", shared.id)]);
        let c = commit(t.id, &commits.last().copied().into_iter().collect::<Vec<_>>(), &format!("c{i}"), 1_700_000_000 + i as i64);
        commits.push(c.id);
        objects.extend([blob, t, c]);
    }
    (objects, commits)
}

#[tokio::test]
async fn push_then_fetch_round_trip() {
    let mem = Mem::with_repo("r");
    let url = format!("{}/r.git", serve(mem.clone()).await);
    let client = Client::default();

    let (objects, commits) = history(5);
    let tip = *commits.last().unwrap();
    let report = client
        .push(&url, None, &[RefUpdate { name: "refs/heads/main".into(), old: ObjectId::ZERO, new: tip }], &objects)
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");
    assert_eq!(mem.ref_of("r", "refs/heads/main"), Some(tip));

    let refs = client.ls_refs(&url, None).await.unwrap();
    assert_eq!(refs.head.as_deref(), Some("refs/heads/main"));
    assert_eq!(refs.head_oid(), Some(tip));

    // Everything.
    let all = client.fetch(&url, None, &FetchArgs::default()).await.unwrap();
    let mut got: Vec<_> = all.objects.iter().map(|o| o.id).collect();
    let mut want: Vec<_> = objects.iter().map(|o| o.id).collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    for o in &all.objects {
        assert_eq!(o, objects.iter().find(|x| x.id == o.id).unwrap());
    }

    // Incremental: we have commit 3, want 4 → commit, tree, blob.
    let inc = client.fetch(&url, None, &FetchArgs { haves: vec![commits[3]], ..Default::default() }).await.unwrap();
    assert_eq!(inc.objects.len(), 3);

    // Shallow.
    let sh = client.fetch(&url, None, &FetchArgs { depth: Some(1), ..Default::default() }).await.unwrap();
    assert_eq!(sh.shallow, vec![tip]);
    assert_eq!(sh.objects.iter().filter(|o| o.kind == Kind::Commit).count(), 1);

    // Filtered: no blobs.
    let f = client.fetch(&url, None, &FetchArgs { filter: Some(Filter::BlobNone), ..Default::default() }).await.unwrap();
    assert!(f.objects.iter().all(|o| o.kind != Kind::Blob));
    assert_eq!(f.objects.len(), 10);

    // Up to date: nothing to fetch.
    let none = client.fetch(&url, None, &FetchArgs { haves: vec![tip], ..Default::default() }).await.unwrap();
    assert!(none.objects.is_empty());

    // Fast-forward push of only the new objects, then a delete.
    let blob = Object::new(Kind::Blob, "next\n");
    let t = tree(&[("100644", "n.txt", blob.id)]);
    let c = commit(t.id, &[tip], "next", 1_800_000_000);
    let report = client
        .push(&url, None, &[RefUpdate { name: "refs/heads/main".into(), old: tip, new: c.id }], &[blob, t, c.clone()])
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");
    let report = client
        .push(&url, None, &[RefUpdate { name: "refs/heads/tmp".into(), old: ObjectId::ZERO, new: c.id }], &[])
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");
    let report = client.push(&url, None, &[RefUpdate { name: "refs/heads/tmp".into(), old: c.id, new: ObjectId::ZERO }], &[]).await.unwrap();
    assert!(report.ok(), "{report:?}");
    assert_eq!(mem.ref_of("r", "refs/heads/tmp"), None);
}

#[tokio::test]
async fn rejected_push_reports_reason() {
    let mem = Mem::with_repo("r");
    mem.update("r", |r| r.protect_main = true);
    let url = format!("{}/r.git", serve(mem.clone()).await);
    let (objects, commits) = history(1);
    let report = Client::default()
        .push(&url, None, &[RefUpdate { name: "refs/heads/main".into(), old: ObjectId::ZERO, new: commits[0] }], &objects)
        .await
        .unwrap();
    assert!(!report.ok());
    assert_eq!(report.unpack, Ok(()));
    assert_eq!(report.refs[0].result, Err("conflict: src/lib.rs changed on main since your base".into()));
    assert!(report.messages.iter().any(|m| m.contains("conflicts with main")), "{:?}", report.messages);

    // Stale old value.
    mem.update("r", |r| r.protect_main = false);
    let report = Client::default()
        .push(&url, None, &[RefUpdate { name: "refs/heads/x".into(), old: commits[0], new: commits[0] }], &objects)
        .await
        .unwrap();
    assert_eq!(report.refs[0].result, Err("stale old value".into()));
}

#[tokio::test]
async fn auth_errors() {
    let mem = Mem::with_repo("p");
    mem.update("p", |r| r.password = Some("pw".into()));
    let url = format!("{}/p.git", serve(mem.clone()).await);
    let c = Client::default();
    let err = c.ls_refs(&url, None).await.unwrap_err().to_string();
    assert!(err.contains("401"), "{err}");
    let creds = code_git::Credentials { username: "x-access-token".into(), password: "pw".into(), vouched: false };
    c.ls_refs(&url, Some(&creds)).await.unwrap();
    let bearer = code_git::Credentials { username: String::new(), password: "pw".into(), vouched: false };
    c.ls_refs(&url, Some(&bearer)).await.unwrap();
    assert!(c.ls_refs(&url.replace("/p.git", "/nope.git"), None).await.unwrap_err().to_string().contains("404"));
}

/// `n` commits, each adding a file of `size` bytes, and an annotated tag on the last; the
/// remote has them all on `main` and `v1`. Returns the remote's URL, every object and the commits.
async fn remote_history(n: usize, size: usize) -> (String, Vec<Object>, Vec<ObjectId>) {
    let mem = Mem::with_repo("r");
    let url = format!("{}/r.git", serve(mem.clone()).await);
    let mut objects = Vec::new();
    let mut commits: Vec<ObjectId> = Vec::new();
    let mut files: Vec<(String, ObjectId)> = Vec::new();
    for i in 0..n {
        let blob = Object::new(Kind::Blob, (0..size).map(|j| (i * 31 + j * 7 + j / 251) as u8).collect::<Vec<_>>());
        files.push((format!("f{i:04}"), blob.id));
        let t = tree(&files.iter().map(|(name, id)| ("100644", name.as_str(), *id)).collect::<Vec<_>>());
        let c = commit(t.id, &commits.last().copied().into_iter().collect::<Vec<_>>(), &format!("c{i}"), 1_700_000_000 + i as i64);
        commits.push(c.id);
        objects.extend([blob, t, c]);
    }
    let tip = *commits.last().unwrap();
    let tag = Object::new(Kind::Tag, format!("object {tip}\ntype commit\ntag v1\ntagger A <a@x> 1700000000 +0000\n\nv1\n"));
    objects.push(tag.clone());
    let updates = [
        RefUpdate { name: "refs/heads/main".into(), old: ObjectId::ZERO, new: tip },
        RefUpdate { name: "refs/tags/v1".into(), old: ObjectId::ZERO, new: tag.id },
    ];
    let report = Client::default().push(&url, None, &updates, &objects).await.unwrap();
    assert!(report.ok(), "{report:?}");
    (url, objects, commits)
}

/// Fetches the history into `store` with `client`, stopping after `stop_after` batches: the
/// commits each batch brought, and the progress seen.
async fn fetch_history(
    client: &Client,
    url: &str,
    store: &std::sync::Mutex<std::collections::HashMap<ObjectId, Object>>,
    stop_after: Option<usize>,
) -> (Vec<Vec<ObjectId>>, Vec<(usize, Option<usize>)>) {
    let has = |o: &ObjectId| store.lock().unwrap().contains_key(o);
    let mut h = client.history(url, None, &[], &[], 20_000, has).await.unwrap();
    let mut batches = Vec::new();
    let mut progress = vec![(h.done(), h.total())];
    while stop_after != Some(batches.len()) {
        let Some(b) = h.next(has).await.unwrap() else { break };
        batches.push(b.objects.iter().filter(|o| o.kind == Kind::Commit).map(|o| o.id).collect());
        store.lock().unwrap().extend(b.objects.into_iter().map(|o| (o.id, o)));
        progress.push((h.done(), h.total()));
    }
    (batches, progress)
}

#[tokio::test]
async fn a_history_over_the_limits_comes_in_batches() {
    let (url, objects, commits) = remote_history(40, 10_000).await;
    // Small limits: the whole history (400 kB of files) is far over what one fetch may bring.
    let client = Client::new(code_git::Limits { max_unpacked_bytes: 100_000, ..Default::default() });
    let err = client.fetch(&url, None, &FetchArgs::default()).await.unwrap_err();
    assert!(code_git::too_large(&err), "{err:#}");

    let store = std::sync::Mutex::new(std::collections::HashMap::new());
    let (batches, progress) = fetch_history(&client, &url, &store, None).await;
    let store = store.into_inner().unwrap();
    // Every object, byte for byte (ids are hashes of the bytes): commit ids match the remote's.
    assert_eq!(store.len(), objects.len());
    for o in &objects {
        assert_eq!(store.get(&o.id), Some(o));
    }
    // Several batches, each commit in one of them, a batch's parents in the batches before it.
    assert!(batches.len() >= 4, "{batches:?}");
    let at = |c: &ObjectId| commits.iter().position(|x| x == c).unwrap();
    let mut seen: Vec<usize> = batches.iter().flatten().map(at).collect();
    seen.sort();
    assert_eq!(seen, (0..40).collect::<Vec<_>>());
    let ranges: Vec<(usize, usize)> = batches.iter().filter(|b| !b.is_empty()).map(|b| (b.iter().map(at).min().unwrap(), b.iter().map(at).max().unwrap())).collect();
    assert!(ranges.windows(2).all(|w| w[0].1 < w[1].0), "{ranges:?}");
    // Progress: from nothing to every commit, never backwards.
    assert_eq!(progress.first(), Some(&(0, Some(40))));
    assert_eq!(progress.last(), Some(&(40, Some(40))));
    assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0), "{progress:?}");
}

#[tokio::test]
async fn a_history_fetched_again_goes_on_from_what_is_stored() {
    let (url, objects, _) = remote_history(40, 10_000).await;
    let client = Client::new(code_git::Limits { max_unpacked_bytes: 100_000, ..Default::default() });
    let store = std::sync::Mutex::new(std::collections::HashMap::new());
    // The first import stops (a restart, a takeover) after two batches.
    let (first, _) = fetch_history(&client, &url, &store, Some(2)).await;
    let before: Vec<ObjectId> = first.iter().flatten().copied().collect();
    assert!(!before.is_empty() && before.len() < 40);

    let (second, progress) = fetch_history(&client, &url, &store, None).await;
    // It starts where the first stopped and fetches none of what the first stored.
    assert_eq!(progress.first(), Some(&(before.len(), Some(40))));
    let again: Vec<ObjectId> = second.iter().flatten().copied().collect();
    assert!(again.iter().all(|c| !before.contains(c)), "fetched again: {again:?}");
    assert_eq!(before.len() + again.len(), 40);
    assert_eq!(store.into_inner().unwrap().len(), objects.len());
}
