//! What S3 documents, asked of the endpoint one by one, and whether `pg_storage::Objects` reads the
//! answers right.

use crate::run::Run;
use anyhow::{Result, anyhow, bail};
use bytes::Bytes;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::{Error, ObjectStoreExt, PutMode, PutOptions, UpdateVersion};
use pg_storage::Objects;
use rand::RngCore;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

fn noise(n: usize) -> Bytes {
    let mut b = vec![0; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.into()
}

fn name(r: &object_store::Result<object_store::PutResult>) -> String {
    match r {
        Ok(_) => "stored".into(),
        Err(Error::AlreadyExists { .. }) => "AlreadyExists".into(),
        Err(Error::Precondition { .. }) => "Precondition".into(),
        Err(Error::NotFound { .. }) => "NotFound".into(),
        Err(e) => e.to_string().chars().take(200).collect(),
    }
}

pub async fn conditions(run: &Run) -> Result<()> {
    let (s, o) = (run.store("rules")?, run.objects("rules")?);
    // First of all: may it do what it needs, and is that all kept?
    match s.get(&Path::from("nothing")).await {
        Err(Error::NotFound { .. }) => run.ok("a key that isn't there: 404"),
        Err(Error::PermissionDenied { .. }) => bail!("a key that isn't there is 403, not 404: s3:ListBucket is missing, or its condition on s3:prefix doesn't hold for GetObject"),
        r => bail!("a key that isn't there: {r:?}"),
    }
    o.put("first", "1".into()).await?;
    if run.meter.versioned.load(std::sync::atomic::Ordering::SeqCst) {
        bail!("the bucket is versioned: it would keep, and bill, everything this run deletes. Use one without versions");
    }

    let create = |key: &'static str, b: Bytes| {
        let s = &s;
        async move { s.put_opts(&Path::from(key), b.into(), PutOptions { mode: PutMode::Create, ..Default::default() }).await }
    };
    let swap = |key: &'static str, b: Bytes, tag: Option<String>| {
        let s = &s;
        async move { s.put_opts(&Path::from(key), b.into(), PutOptions { mode: PutMode::Update(UpdateVersion { e_tag: tag, version: None }), ..Default::default() }).await }
    };
    let a = create("a", "one".into()).await?;
    let again = name(&create("a", "two".into()).await);
    run.expect(again == "AlreadyExists", format!("creating a key that is there: {again}"));
    let (head, got) = (s.head(&Path::from("a")).await?.e_tag, s.get(&Path::from("a")).await?.meta.e_tag);
    let listed = s.list(Some(&Path::from("a"))).try_collect::<Vec<_>>().await?;
    let listed = if listed.is_empty() { s.list(None).try_filter(|m| std::future::ready(m.location.filename() == Some("a"))).try_next().await?.and_then(|m| m.e_tag) } else { listed[0].e_tag.clone() };
    run.expect(a.e_tag.is_some() && a.e_tag == head && head == got && got == listed, format!("one ETag from PUT, HEAD, GET and LIST: {:?} {head:?} {got:?} {listed:?}", a.e_tag));
    let b = swap("a", "three".into(), a.e_tag.clone()).await?;
    let stale = name(&swap("a", "four".into(), a.e_tag.clone()).await);
    run.expect(stale == "Precondition", format!("replacing a version that isn't there any more: {stale}"));
    let gone = name(&swap("missing", "x".into(), b.e_tag.clone()).await);
    run.expect(gone == "Precondition", format!("replacing a key that isn't there: {gone}"));
    run.expect(o.get("a").await?.as_deref() == Some(b"three"), "the refused writes left nothing");

    // Ours: the same bytes again are the same write.
    let v = o.put_new("b", "one".into()).await?.ok_or_else(|| anyhow!("a free key is refused"))?;
    let (same, other) = (o.put_new("b", "one".into()).await?, o.put_new("b", "two".into()).await?);
    run.expect(same.as_ref() == Some(&v) && other.is_none(), "put_new: its own earlier write counts, another's doesn't");
    let w = o.put_if("b", "two".into(), Some(&v)).await?;
    let (same, other) = (o.put_if("b", "two".into(), Some(&v)).await?, o.put_if("b", "three".into(), Some(&v)).await?);
    run.expect(w.is_some() && same == w && other.is_none(), "put_if: its own earlier write counts, another's doesn't");
    run.expect(o.put_if("missing", "x".into(), w.as_ref()).await?.is_none(), "put_if of a key that is gone: refused");
    Ok(())
}

/// `n` writers at once with bytes of their own: how many were told that theirs is there, whose is, and
/// how many got an error.
async fn race(o: &Objects, key: &str, n: usize, size: usize, from: Option<&pg_storage::ObjectVersion>) -> Result<(usize, bool, Vec<String>)> {
    let bodies: Vec<Bytes> = (0..n).map(|_| noise(size)).collect();
    let told = join_all(bodies.iter().map(|b| o.put_if(key, b.clone(), from))).await;
    let there = o.get(key).await?.ok_or_else(|| anyhow!("nothing is there after a race"))?;
    let winners: Vec<_> = told.iter().zip(&bodies).filter(|(t, _)| matches!(t, Ok(Some(_)))).map(|(_, b)| b).collect();
    let errors: Vec<String> = told.iter().filter_map(|t| t.as_ref().err().map(|e| format!("{e:#}").chars().take(200).collect())).collect();
    Ok((winners.len(), winners.first().is_some_and(|w| **w == there), errors))
}

pub async fn races(run: &Run) -> Result<()> {
    let o = run.objects("races")?;
    for (what, size, rounds) in [("1 KB", 1 << 10, 15), ("1 MB", 1 << 20, 4)] {
        let (mut wrong, mut errors) = (Vec::new(), Vec::new());
        for i in 0..rounds {
            let key = format!("create-{size}-{i}");
            let (n, right, e) = race(&o, &key, 16, size, None).await?;
            let v = o.version(&key).await?;
            let (m, also, f) = race(&o, &key, 16, size, v.as_ref()).await?;
            if (n, right, m, also) != (1, true, 1, true) {
                wrong.push(format!("round {i}: {n} created it (right: {right}), {m} replaced it (right: {also})"));
            }
            errors.extend(e.into_iter().chain(f));
        }
        run.expect(wrong.is_empty(), format!("16 at once create a key, then replace it, {what} each, {rounds} times: one wins {}", wrong.join("; ")));
        if !errors.is_empty() {
            run.note(format!("{} of them got an error instead of an answer, such as: {}", errors.len(), errors[0]));
        }
    }

    // A large create is on its way when a small one of the same key comes.
    let mut told = Vec::new();
    for i in 0..4 {
        let (key, large) = (format!("slow-{i}"), noise(16 << 20));
        let small = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            o.put_new(&key, "small".into()).await
        };
        let (large_won, small_won) = tokio::join!(o.put_new(&key, large), small);
        let is_small = o.get(&key).await?.is_some_and(|b| b.len() == 5);
        told.push((large_won.is_ok_and(|v| v.is_some()), small_won.is_ok_and(|v| v.is_some()), is_small));
    }
    run.expect(told.iter().all(|(l, s, small)| l != s && s == small), format!("16 MB and 5 bytes create one key at the same time (large won, small won, small is there): {told:?}"));

    // The same with a replace: what a node that takes a database over does to the last write of the one before.
    let mut told = Vec::new();
    for i in 0..4 {
        let (key, large) = (format!("slow-swap-{i}"), noise(16 << 20));
        let v = o.put_new(&key, "old".into()).await?;
        let small = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            o.put_if(&key, "small".into(), v.as_ref()).await
        };
        let (large_won, small_won) = tokio::join!(o.put_if(&key, large, v.as_ref()), small);
        let is_small = o.get(&key).await?.is_some_and(|b| b.len() == 5);
        told.push((large_won.is_ok_and(|v| v.is_some()), small_won.is_ok_and(|v| v.is_some()), is_small));
    }
    run.expect(told.iter().all(|(l, s, small)| l != s && s == small), format!("16 MB and 5 bytes replace one version at the same time (large won, small won, small is there): {told:?}"));

    // The same bytes twice at once: what the log does with a segment that takes long.
    let mut both = 0;
    for i in 0..20 {
        let (key, b) = (format!("twice-{i}"), noise(20_000));
        let (x, y) = tokio::join!(o.put_new(&key, b.clone()), o.put_new(&key, b));
        both += usize::from(x?.is_some() && y?.is_some());
    }
    run.expect(both == 20, format!("a segment sent twice at once is stored to both, {both} of 20 times"));

    // Deletes in between. S3 documents 409 for some of these.
    let mut errors = Vec::new();
    for i in 0..20 {
        let key = format!("deleted-{i}");
        let v = o.put_new(&key, "old".into()).await?;
        let (_, swapped, created) = tokio::join!(o.delete(&key), o.put_if(&key, "swapped".into(), v.as_ref()), o.put_new(&key, "created".into()));
        errors.extend([swapped.err(), created.err()].into_iter().flatten().map(|e| format!("{e:#}").chars().take(200).collect::<String>()));
    }
    run.ok(format!("deletes, replaces and creates of one key at once, 20 times: {} errors {}", errors.len(), errors.first().map_or("", |e| e)));
    Ok(())
}

pub async fn lists_and_ranges(run: &Run) -> Result<()> {
    let o = run.objects("lists")?;
    // More than a page of 1,000, and names whose order is by bytes.
    let keys: BTreeSet<String> = (0..1100).map(|i| format!("many/{:x}-{i:05}", i % 7)).chain(["many/Z", "many/a!", "many/a-", "many/a.b", "many/a_"].map(String::from)).collect();
    futures::stream::iter(keys.iter().map(|k| o.put(k, Bytes::new()))).buffer_unordered(32).try_collect::<Vec<_>>().await?;
    let listed: Vec<String> = o.list("many/").await?.into_iter().map(|k| k.0).collect();
    run.expect(listed.iter().eq(keys.iter()), format!("{} keys listed right after they were written, in the order of their bytes ({} came)", keys.len(), listed.len()));
    let from = listed.get(1050).cloned().unwrap_or_default();
    let after: Vec<String> = o.list_after("many/", &from).await?.into_iter().map(|k| k.0).collect();
    run.expect(listed.iter().skip(1051).eq(after.iter()), format!("a list that begins after a key: {} of {}", after.len(), listed.len().saturating_sub(1051)));
    o.delete_all(keys.into_iter()).await?;
    let left = o.list("many/").await?.len();
    run.expect(left == 0, format!("deleted a thousand to a request, and {left} listed right after"));
    o.delete_all(["never/was".to_string()].into_iter()).await?;
    o.delete("never/was").await?;
    run.ok("deleting what isn't there is no error");

    // One writes an index and then deletes the segment that it covers. Whoever no longer finds the segment has to
    // find the index when it lists after that, over a connection of its own: a takeover believes the end of a
    // log by it.
    let (other, mut seen, mut wrong) = (run.objects("lists")?, 0, Vec::new());
    for i in 0..40 {
        let (segment, index) = (format!("order/{i}/seg/1"), format!("order/{i}/idx/1"));
        o.put(&segment, "segment".into()).await?;
        let write = async {
            o.put(&index, "index".into()).await?;
            o.delete(&segment).await
        };
        let read = async {
            for _ in 0..200 {
                if other.list(&format!("order/{i}/seg/")).await?.is_empty() {
                    return anyhow::Ok(Some(other.list(&format!("order/{i}/idx/")).await?.len() == 1));
                }
            }
            Ok(None)
        };
        let (written, found) = tokio::join!(write, read);
        written?;
        match found? {
            Some(true) => seen += 1,
            Some(false) => wrong.push(i),
            None => {}
        }
    }
    run.expect(wrong.is_empty() && seen > 0, format!("an index is listed once the segment deleted after it isn't, {seen} of 40 times (wrong in {wrong:?})"));

    let body = noise(100_000);
    o.put("range", body.clone()).await?;
    run.expect(o.get_range("range", 10..20).await?.as_deref() == Some(&body[10..20]), "a range in the middle");
    let end = o.get_range_sized("range", 99_990..200_000).await?;
    run.expect(end.as_ref().is_some_and(|(b, size)| *b == body[99_990..] && *size == 100_000), "a range that goes past the end is cut, and the size told");
    let tail = o.get_suffix("range", 100).await?;
    run.expect(tail.as_ref().is_some_and(|(b, size)| *b == body[99_900..] && *size == 100_000), "the last bytes, and the size told");
    run.expect(o.get_suffix("range", 1 << 20).await.ok().flatten().is_some_and(|(b, _)| b == body), "the last bytes of an object that has fewer");
    run.expect(o.get_range("range", 100_000..100_010).await.is_err(), "a range past the end is an error, not empty");
    run.expect(o.get_range("nothing", 0..10).await?.is_none(), "a range of nothing: 404");
    let mut stale = 0;
    for i in 0..50 {
        let b = Bytes::from(format!("version {i}"));
        o.put("overwritten", b.clone()).await?;
        stale += usize::from(o.get("overwritten").await? != Some(b));
    }
    run.expect(stale == 0, format!("read right after it's overwritten, 50 times: {stale} old answers"));
    Ok(())
}

pub async fn large(run: &Run) -> Result<()> {
    let o = run.objects("large")?;
    let body = noise(48 << 20);
    let began = Instant::now();
    o.put("whole", body.clone()).await?;
    let put = began.elapsed();
    let began = Instant::now();
    o.upload("parts", &body[..]).await?;
    let parts = began.elapsed();
    let began = Instant::now();
    let (whole, parts_back) = (o.get("whole").await?, o.get("parts").await?);
    run.expect(whole.as_ref() == Some(&body) && parts_back.as_ref() == Some(&body), "48 MB in one request and in parts, and back, byte for byte");
    let mbs = |mb: f64, t: Duration| mb / t.as_secs_f64();
    run.note(format!("one PUT {:.0} MB/s, in parts {:.0} MB/s, read {:.0} MB/s. (A PUT has 30 s: a table of 32 MB needs {:.1} MB/s)", mbs(50.3, put), mbs(50.3, parts), mbs(100.7, began.elapsed()), 33.6 / 30.0));
    Ok(())
}
