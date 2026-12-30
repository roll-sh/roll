//! A commit that one owner of the metadata hands to the next (`s3_store::handed`).

use s3_store::handed::{Answer, Asker, Handed, MAX_WAIT_MS, No, What};
use s3_store::*;
use std::sync::Arc;

const BYTES: &[u8] = b"handed over";

async fn store() -> (Arc<Store>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Store::open(StoreConfig::new(dir.path().join("meta")).manual(), test_backend("handed").await).await.unwrap(), dir)
}

fn body() -> ByteStream {
    bytes_body(bytes::Bytes::from_static(BYTES))
}

/// An upload of `key` whose bytes are in object storage, to be committed.
async fn put(s: &Arc<Store>, b: &Bucket, key: &str) -> Handed {
    let id = s.new_blob();
    let up = s.put_blob(&id, &b.id, key, body(), BYTES.len() as u64, None).await.unwrap();
    let obj = NewObject { blob_id: id.clone(), size: up.size, crc32c: up.crc32c, etag: "etag".into(), headers: Default::default(), checksum: None };
    Handed {
        id,
        bucket: b.name.clone(),
        bucket_id: b.id.clone(),
        key: key.into(),
        by: s.now() + 20_000,
        seen: s.last_seen(&b.id, key, None).unwrap(),
        bytes: BYTES.len() as u64,
        origin: Asker::default(),
        what: What::Put { obj: Box::new(obj), cond: WriteCondition::none(), lock: ObjectLock::default(), enc: None },
    }
}

/// As it arrives at another node.
fn sent(h: &Handed) -> Handed {
    serde_json::from_slice(&serde_json::to_vec(h).unwrap()).unwrap()
}

fn version(a: Answer) -> ObjectMeta {
    match a {
        Answer::Put(m) => *m,
        a => panic!("{a:?}"),
    }
}

fn no(a: Answer) -> No {
    match a {
        Answer::No(n) => n,
        a => panic!("{a:?}"),
    }
}

fn versions(s: &Store, bucket: &str) -> usize {
    s.list_versions(bucket, &VersionsQuery { max_keys: 100, ..Default::default() }).unwrap().versions.len()
}

async fn versioned(s: &Arc<Store>, name: &str) -> Bucket {
    s.create_bucket(name, BucketOptions::default()).await.unwrap();
    s.update_bucket(name, BucketUpdate { versioning: Some("Enabled".into()), ..Default::default() }).await.unwrap()
}

#[tokio::test]
async fn asked_again_it_answers_the_same() {
    let (s, _dir) = store().await;
    let b = versioned(&s, "again").await;
    let h = sent(&put(&s, &b, "k").await);
    let first = version(s.commit_handed(&h).await.unwrap());
    assert_eq!((first.key.as_str(), first.size, first.etag.as_str()), ("k", BYTES.len() as u64, "etag"));
    assert_eq!(s.get_object("again", "k").unwrap(), first);
    let again = version(s.commit_handed(&h).await.unwrap());
    assert_eq!(again, first);
    // Also once something newer is there, which stays.
    let newer = put(&s, &b, "k").await;
    let newer = version(s.commit_handed(&newer).await.unwrap());
    assert_eq!(version(s.commit_handed(&h).await.unwrap()), first);
    assert_eq!(s.get_object("again", "k").unwrap().version_id, newer.version_id);
    assert_eq!(versions(&s, "again"), 2);
    // Billed once each.
    s.flush_meter().unwrap();
    let billed: u64 = s.usage(Some(&b.id), "2000-01-01").unwrap().iter().map(|u| u.bytes_in).sum();
    assert_eq!(billed, 2 * BYTES.len() as u64);
}

#[tokio::test]
async fn it_never_replaces_what_its_sender_didnt_know() {
    let (s, _dir) = store().await;
    let b = versioned(&s, "newer").await;
    let old = put(&s, &b, "k").await;
    let newer = put(&s, &b, "k").await;
    let newer = version(s.commit_handed(&newer).await.unwrap());
    assert!(matches!(no(s.commit_handed(&old).await.unwrap()), No::Late(_)));
    assert!(matches!(no(s.commit_handed(&old).await.unwrap()), No::Late(_)), "and says so again");
    // By its own condition it's refused as such.
    let mut absent = put(&s, &b, "k").await;
    absent.seen = None;
    if let What::Put { cond, .. } = &mut absent.what {
        cond.if_none_match = Some("*".into());
    }
    assert_eq!(no(s.commit_handed(&absent).await.unwrap()), No::PreconditionFailed);
    assert_eq!(no(s.commit_handed(&absent).await.unwrap()), No::PreconditionFailed);
    assert_eq!((s.get_object("newer", "k").unwrap().version_id, versions(&s, "newer")), (newer.version_id, 1));
}

#[tokio::test]
async fn what_isnt_its_uploads_is_refused() {
    let (s, _dir) = store().await;
    let b = versioned(&s, "own").await;
    let there = put(&s, &b, "k").await;
    s.commit_handed(&there).await.unwrap();
    // Another object's blob, under its id or its own.
    let mut h = put(&s, &b, "other").await;
    let What::Put { obj, .. } = &there.what else { unreachable!() };
    let (mine, theirs) = (h.id.clone(), obj.clone());
    h.what = What::Put { obj: theirs.clone(), cond: WriteCondition::none(), lock: ObjectLock::default(), enc: None };
    assert!(matches!(no(s.commit_handed(&h).await.unwrap()), No::InvalidRequest(_)));
    // Bytes that aren't there, or not as many.
    let mut short = put(&s, &b, "other").await;
    if let What::Put { obj, .. } = &mut short.what {
        obj.size += 1;
    }
    assert!(matches!(no(s.commit_handed(&short).await.unwrap()), No::Late(_)));
    h.id = "0".repeat(mine.len());
    h.what = What::Put { obj: Box::new(NewObject { blob_id: h.id.clone(), ..*theirs }), cond: WriteCondition::none(), lock: ObjectLock::default(), enc: None };
    assert!(matches!(no(s.commit_handed(&h).await.unwrap()), No::Late(_)));
    // Too late, or for too long.
    let mut late = put(&s, &b, "other").await;
    late.by = s.now() - 1;
    assert!(matches!(no(s.commit_handed(&late).await.unwrap()), No::Late(_)));
    late.by = s.now() + 2 * MAX_WAIT_MS;
    assert!(matches!(no(s.commit_handed(&late).await.unwrap()), No::InvalidRequest(_)));
    assert!(matches!(s.get_object("own", "other"), Err(StoreError::NoSuchKey(_))));
    // The object that is there keeps its blob.
    assert!(s.open_blob(&s.get_object("own", "k").unwrap(), None).await.is_ok());
}

#[tokio::test]
async fn its_bucket_is_the_one_it_began_in() {
    let (s, _dir) = store().await;
    let b = s.create_bucket("moved", BucketOptions::default()).await.unwrap();
    let h = put(&s, &b, "k").await;
    let up = s.create_upload("moved", "p", ObjectHeaders::default(), None, None).await.unwrap();
    let data = s.put_part_data(&up, 1, body(), BYTES.len() as u64).await.unwrap();
    s.delete_bucket("moved", true).await.unwrap();
    s.create_bucket("moved", BucketOptions::default()).await.unwrap();
    assert_eq!(no(s.commit_handed(&h).await.unwrap()), No::NoSuchBucket("moved".into()));
    let what = What::Part { upload: up.id.clone(), part: 1, data, etag: "e".into(), checksum: None };
    let part = Handed { id: "part-1".into(), what, key: "p".into(), ..put(&s, &b, "p").await };
    assert_eq!(no(s.commit_handed(&part).await.unwrap()), No::NoSuchBucket("moved".into()));
    assert!(s.list_objects("moved", &ListQuery { max_keys: 10, ..Default::default() }).unwrap().objects.is_empty());
}

#[tokio::test]
async fn parts() {
    let (s, _dir) = store().await;
    let b = s.create_bucket("parts", BucketOptions::default()).await.unwrap();
    let up = s.create_upload("parts", "p", ObjectHeaders::default(), None, None).await.unwrap();
    let hand = async |id: &str, etag: &str| {
        let data = s.put_part_data(&up, 1, body(), BYTES.len() as u64).await.unwrap();
        let what = What::Part { upload: up.id.clone(), part: 1, data, etag: etag.into(), checksum: None };
        Handed { id: id.into(), bucket: b.name.clone(), bucket_id: b.id.clone(), key: "p".into(), by: s.now() + 20_000, seen: s.last_seen(&b.id, "p", Some((&up.id, 1))).unwrap(), bytes: 1, origin: Asker::default(), what }
    };
    let (one, late) = (hand("part-a", "a").await, hand("part-b", "b").await);
    for _ in 0..2 {
        assert!(matches!(s.commit_handed(&sent(&one)).await.unwrap(), Answer::Part(p) if p.etag == "a"));
    }
    assert!(matches!(no(s.commit_handed(&late).await.unwrap()), No::Late(_)), "the client sent the part again meanwhile");
    let there = s.list_parts("parts", &up.id, 0, 10).unwrap().0;
    assert_eq!(there.iter().map(|p| p.etag.as_str()).collect::<Vec<_>>(), ["a"]);
    let elsewhere = Handed { key: "q".into(), id: "part-c".into(), ..hand("part-c", "c").await };
    assert!(matches!(no(s.commit_handed(&elsewhere).await.unwrap()), No::NoSuchUpload(_)));
}
