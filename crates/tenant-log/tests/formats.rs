//! What an earlier release left in object storage, opened by this one (docs/databases/README.md, "What a release may write").

mod common;

use common::*;
use futures::TryStreamExt;
use kept_formats::{from_text, kept, to_text};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(100 * 365 * 86_400);

async fn commit(t: &Tenant, text: &str) -> Lsn {
    let lsn = t.append(&[text.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// A tenant with history, a branch of it, one whose owner died with commits in the log, and one that is deleted.
async fn left(b: &Arc<Bucket>) {
    let log = Log::start("one", b.objects(), quick()).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    for n in 1..=3 {
        commit(&t, &format!("a {n}")).await;
    }
    let key = t.new_key("table");
    b.objects().put(&key, "rows up to 2".into()).await.unwrap();
    t.advance(State { state: serde_json::json!({ "table": key }), covered: 2, refs: vec![key.clone()] }).await.unwrap();
    commit(&t, "a 4").await;
    t.close().await.unwrap();
    log.branch("kv/a", "kv/branch", At::Lsn(3), LONG).await.unwrap();
    log.create("kv/gone", state(0, &[]), LONG).await.unwrap();
    log.delete("kv/gone").await.unwrap();
    log.create("kv/open", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/open").await.unwrap().tenant;
    for n in 1..=6 {
        commit(&t, &format!("open {n}")).await;
    }
    log.flush().await.unwrap();
    log.collect_garbage().await.unwrap();
}

async fn read(log: &Arc<Log>, id: &str) -> (State, Vec<String>) {
    let o = log.open(id).await.unwrap();
    let frames: Vec<Frame> = o.replay.try_collect().await.unwrap();
    commit(&o.tenant, "one more").await;
    o.tenant.close().await.unwrap();
    (o.state, frames.iter().map(|f| format!("{} {}", f.lsn, String::from_utf8_lossy(&f.payload))).collect())
}

#[tokio::test]
async fn what_an_earlier_release_left_is_all_there() {
    let of = |name| kept(env!("CARGO_MANIFEST_DIR"), name);
    let new = Bucket::new(1, Faults::default());
    left(&new).await;
    let all = new.all().await;
    of("bucket").once(1, || to_text(&all));
    for (version, text) in of("bucket").all() {
        let b = Bucket::of(from_text(&text)).await;
        let log = Log::start("two", b.objects(), quick()).await.unwrap();
        let (a, frames) = read(&log, "kv/a").await;
        assert_eq!((a.covered, a.refs.len(), &frames[..]), (2, 1, &["3 a 3".to_string(), "4 a 4".into()][..]), "version {version}");
        assert_eq!(b.objects().get(&a.refs[0]).await.unwrap().unwrap(), "rows up to 2");
        let (branch, frames) = read(&log, "kv/branch").await;
        assert_eq!((branch.covered, branch.refs, &frames[..]), (2, a.refs, &["3 a 3".to_string()][..]), "version {version}");
        assert_eq!(read(&log, "kv/open").await.1, (1..=6).map(|n| format!("{n} open {n}")).collect::<Vec<_>>(), "version {version}");
        assert!(matches!(log.open("kv/gone").await, Err(Error::NotFound(_))));
        // Its history too, and what nobody needs is still found.
        log.branch("kv/a", "kv/old", At::Lsn(1), LONG).await.unwrap();
        assert_eq!(read(&log, "kv/old").await, (state(0, &[]), vec!["1 a 1".to_string()]));
        assert_eq!(log.collect_garbage().await.unwrap().held, [""; 0]);
    }
}
