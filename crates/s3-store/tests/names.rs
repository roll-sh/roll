//! A request keeps to the bucket that it found first by a name (`s3_store::named`): every call that takes one.

use s3_store::named::one_bucket_a_name;
use s3_store::*;
use std::sync::Arc;

async fn store() -> (Arc<Store>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Store::open(StoreConfig::new(dir.path().join("meta")).manual(), test_backend("names").await).await.unwrap(), dir)
}

async fn blob(s: &Arc<Store>, bucket: &str, key: &str) -> NewObject {
    let id = s.new_blob();
    let b = s.bucket_by_id(bucket).unwrap().unwrap();
    let up = s.put_blob(&id, &b.id, key, bytes_body(bytes::Bytes::from_static(b"mine")), 4, None).await.unwrap();
    NewObject { blob_id: id, size: 4, crc32c: up.crc32c, etag: "e".into(), headers: Default::default(), checksum: None }
}

type Call = for<'a> fn(&'a Arc<Store>, &'a str, NewObject) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + 'a>>;

macro_rules! calls {
    ($(($what:literal, $s:ident, $b:ident, $put:ident, $call:expr),)*) => {
        vec![$(($what, (|$s, $b, $put| Box::pin(async move { let _ = &$put; $call })) as Call)),*]
    };
}

/// Everything that takes a bucket's name, each with a pair of buckets of its own, in a request that found the bucket before the
/// name changed hands.
#[tokio::test]
async fn a_name_stays_its_buckets_for_a_request() {
    let (s, _dir) = store().await;
    let mine = s.create_bucket("mine", Default::default()).await.unwrap();
    s.commit_put("mine", "src", blob(&s, &mine.id, "src").await, &WriteCondition::none()).await.unwrap();
    let other = s.create_account("other", None).await.unwrap();
    let calls = calls![
        ("commit_put", s, b, put, s.commit_put(b, "new", put, &WriteCondition::none()).await.map(drop)),
        ("copy to it", s, b, put, s.copy_object("mine", "src", b, "new", &Default::default()).await.map(drop)),
        ("copy from it", s, b, put, s.copy_object(b, "k", "mine", &format!("from-{b}"), &Default::default()).await.map(drop)),
        ("copy to it anew", s, b, put, s.copy_object_new_blob("mine", "src", b, "new", &Default::default(), None, None).await.map(drop)),
        ("rename", s, b, put, s.rename_object(b, "k", "l", &Default::default(), &Default::default()).await.map(drop)),
        ("append", s, b, put, s.append_base(b, "k", 4).map(drop)),
        ("append's commit", s, b, put, {
            let new = PreparedAppend { blob: Some(put.blob_id.clone()), base_blob: None, base_size: 0, size: 4, crc32c: put.crc32c, part_sizes: vec![4] };
            s.commit_append(b, "new", new, "e".into(), None, Default::default(), None).await.map(drop)
        }),
        ("restore", s, b, put, s.restore(b, "k", 1).await.map(drop)),
        ("Object Lock", s, b, put, s.put_object_lock(b, Default::default()).await.map(drop)),
        ("retention", s, b, put, s.put_retention(b, "k", None, None, false).await.map(drop)),
        ("legal hold", s, b, put, s.put_legal_hold(b, "k", None, true).await.map(drop)),
        ("ACL", s, b, put, s.set_object_acl(b, "k", None, None).await),
        ("delete", s, b, put, s.delete_object(b, "k", None).await.map(drop)),
        ("delete versions", s, b, put, s.delete_versions(b, &[("k".into(), None)], false).await.map(drop)),
        ("delete prefix", s, b, put, s.delete_prefix(b, "").await.map(drop)),
        ("create upload", s, b, put, s.create_upload(b, "k", Default::default(), None, None).await.map(drop)),
        ("tags", s, b, put, s.put_tags(b, "k", Default::default()).await),
        ("trash", s, b, put, s.list_trash(b, "", None, 10).map(drop)),
        ("settings", s, b, put, s.update_bucket(b, BucketUpdate { public: Some(true), ..Default::default() }).await.map(drop)),
        ("policy", s, b, put, s.set_bucket_policy(b, None).await),
        ("config", s, b, put, s.set_bucket_config(b, "cors", "", None, None).await),
        ("branch", s, b, put, s.branch_bucket(b, &format!("{b}-br")).await.map(drop)),
        ("delete bucket", s, b, put, s.delete_bucket(b, true).await),
        ("get", s, b, put, s.get_object(b, "k").map(drop)),
        ("list", s, b, put, s.list_objects(b, &ListQuery { max_keys: 10, ..Default::default() }).map(drop)),
        ("uploads", s, b, put, s.list_uploads(b, &UploadsQuery { max_uploads: 10, ..Default::default() }).map(drop)),
        ("bucket", s, b, put, s.bucket(b).map(drop)),
    ];
    let mut through = Vec::new();
    for (i, (what, call)) in calls.into_iter().enumerate() {
        let name = format!("shared-{i}");
        let old = s.create_bucket(&name, Default::default()).await.unwrap();
        let r = one_bucket_a_name(async {
            assert_eq!(s.bucket(&name).unwrap().id, old.id);
            let put = blob(&s, &old.id, "k").await;
            s.delete_bucket(&name, true).await.unwrap();
            // (Another request.)
            let (t, account, n) = (s.clone(), other.id.clone(), name.clone());
            tokio::spawn(async move {
                let b = t.create_bucket_in(&account, &n, Default::default()).await.unwrap();
                t.commit_put(&n, "k", blob(&t, &b.id, "k").await, &WriteCondition::none()).await.unwrap();
            })
            .await
            .unwrap();
            call(&s, &name, put).await
        })
        .await;
        let kept = s.list_objects(&name, &ListQuery { max_keys: 10, ..Default::default() }).map(|p| p.objects.iter().map(|o| o.key.clone()).collect::<Vec<_>>());
        if !matches!(r, Err(StoreError::NoSuchBucket(_))) || kept.as_deref().ok() != Some(&["k".to_string()]) || s.bucket(&name).unwrap().public {
            through.push(format!("{what}: {r:?}, {kept:?}"));
        }
    }
    assert!(through.is_empty(), "{} went through: {through:#?}", through.len());
}

/// What a request makes by a name is its own from the write on.
#[tokio::test]
async fn a_new_bucket_is_its_makers() {
    let (s, _dir) = store().await;
    one_bucket_a_name(async {
        s.create_bucket("again", Default::default()).await.unwrap();
        s.delete_bucket("again", true).await.unwrap();
        let b = s.create_bucket("again", Default::default()).await.unwrap();
        assert_eq!(s.bucket("again").unwrap().id, b.id);
        s.commit_put("again", "k", blob(&s, &b.id, "k").await, &WriteCondition::none()).await.unwrap();
    })
    .await;
}
