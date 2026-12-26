//! The service over HTTP, by a client that sends what the toolkit, BuildKit and sccache send.

mod common;

use common::*;
use prost::Message;
use serde_json::json;

#[tokio::test]
async fn a_small_archive_is_saved_and_restored() {
    let c = start().await;
    let data = bytes(1000);
    assert!(c.find("main", "npm-1", &[]).await.is_none());
    c.save("main", "npm-1", &data).await;
    let (key, url) = c.find("main", "npm-1", &[]).await.unwrap();
    assert_eq!(key, "npm-1");
    // `downloadCacheHttpClient`: one plain GET, checked against its Content-Length.
    let r = c.http.get(&url).send().await.unwrap();
    assert_eq!(r.content_length(), Some(1000));
    assert_eq!(r.bytes().await.unwrap(), data);
    assert_eq!(c.service.usage("acme").await.unwrap(), 1000);
    assert_eq!(c.service.usage("other").await.unwrap(), 0);
    // The version is part of the name.
    let (_, r) = c.call("main", "GetCacheEntryDownloadURL", json!({ "key": "npm-1", "version": "other" })).await;
    assert_eq!(r["ok"], false);
}

#[tokio::test]
async fn a_large_archive_goes_up_in_blocks_and_comes_down_in_ranges() {
    let c = start().await;
    let data = bytes(5 * BLOCK + 123);
    c.save("main", "target", &data).await;
    let (_, url) = c.find("main", "target", &[]).await.unwrap();
    assert_eq!(c.get(&url, None).await, (200, data.clone()));
    // `downloadCacheStorageSDK`: the size, then ranges, here across blocks.
    let head = c.http.head(&url).send().await.unwrap();
    assert_eq!(head.headers()["content-length"], data.len().to_string().as_str());
    let (from, to) = (BLOCK - 10, 3 * BLOCK + 10);
    let r = c.http.get(&url).header("x-ms-range", format!("bytes={from}-{}", to - 1)).send().await.unwrap();
    assert_eq!(r.status(), 206);
    assert_eq!(r.headers()["content-range"], format!("bytes {from}-{}/{}", to - 1, data.len()).as_str());
    assert_eq!(r.bytes().await.unwrap(), data[from..to]);
    // BuildKit resumes from an offset; sccache uses the standard header.
    assert_eq!(c.get(&url, Some(("x-ms-range", "bytes=70000-"))).await, (206, data[70000..].to_vec()));
    assert_eq!(c.get(&url, Some(("range", "bytes=0-0"))).await, (206, data[..1].to_vec()));
    assert_eq!(c.get(&url, Some(("range", "bytes=9999999-"))).await.0, 416);
}

#[tokio::test]
async fn sccache_calls_in_protobuf() {
    #[derive(prost::Message)]
    struct Request {
        #[prost(string, tag = "2")]
        key: String,
        #[prost(string, tag = "3")]
        version: String,
    }
    #[derive(prost::Message)]
    struct Finalize {
        #[prost(string, tag = "2")]
        key: String,
        #[prost(int64, tag = "3")]
        size_bytes: i64,
        #[prost(string, tag = "4")]
        version: String,
    }
    #[derive(prost::Message)]
    struct Find {
        #[prost(string, tag = "2")]
        key: String,
        #[prost(string, tag = "4")]
        version: String,
    }
    #[derive(prost::Message)]
    struct Url {
        #[prost(bool, tag = "1")]
        ok: bool,
        #[prost(string, tag = "2")]
        url: String,
    }
    #[derive(prost::Message)]
    struct Finalized {
        #[prost(bool, tag = "1")]
        ok: bool,
        #[prost(int64, tag = "2")]
        entry_id: i64,
    }
    let c = start().await;
    let call = async |method: &str, body: Vec<u8>| {
        let url = format!("{}/twirp/github.actions.results.api.v1.CacheService/{method}", c.at("main"));
        let r = c.http.post(url).header("authorization", "Bearer github's").header("content-type", "application/protobuf").body(body).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.headers()["content-type"].to_str().unwrap()), (200, "application/protobuf"));
        r.bytes().await.unwrap()
    };
    let (key, version) = ("sccache/a/b".to_string(), VERSION.to_string());
    let reserved = Url::decode(call("CreateCacheEntry", Request { key: key.clone(), version: version.clone() }.encode_to_vec()).await).unwrap();
    assert!(reserved.ok);
    c.upload(&reserved.url, b"object").await;
    let done = Finalized::decode(call("FinalizeCacheEntryUpload", Finalize { key: key.clone(), size_bytes: 6, version: version.clone() }.encode_to_vec()).await).unwrap();
    assert!(done.ok && done.entry_id > 0);
    let found = Url::decode(call("GetCacheEntryDownloadURL", Find { key, version }.encode_to_vec()).await).unwrap();
    assert_eq!(c.get(&found.url, None).await, (200, b"object".to_vec()));
}

#[tokio::test]
async fn keys_match_in_githubs_order() {
    let c = start().await;
    for key in ["npm-linux-a", "npm-linux-b", "npm-mac-c", "npm-linux", "npm-linux_z"] {
        c.save("main", key, key.as_bytes()).await;
    }
    let m = async |key: &str, restore: &[&str]| c.matched("main", key, restore).await;
    assert_eq!(m("npm-linux-a", &["npm-"]).await.unwrap(), "npm-linux-a", "exactly");
    assert_eq!(m("npm-linux-", &[]).await.unwrap(), "npm-linux-b", "the newest the key is a prefix of");
    assert_eq!(m("npm-linux-x", &["npm-linux-", "npm-"]).await.unwrap(), "npm-linux-b", "the first restore key that matches");
    assert_eq!(m("npm-linux-x", &["nothing", "npm-mac"]).await.unwrap(), "npm-mac-c");
    assert_eq!(m("npm-linux-x", &["npm-linux"]).await.unwrap(), "npm-linux", "a restore key exactly, though a newer one starts with it");
    assert_eq!(m("npm-win", &["npm%", "npm_"]).await, None, "no wildcards");
    // A branch's own entries come first, even a restore key's before the exact key on main.
    c.save("feature", "npm-linux-old", b"x").await;
    assert_eq!(c.matched("feature", "npm-linux-a", &["npm-linux-"]).await.unwrap(), "npm-linux-old");
    assert_eq!(c.matched("feature", "npm-linux-a", &[]).await.unwrap(), "npm-linux-a", "then main's");
    let (status, r) = c.call("main", "GetCacheEntryDownloadURL", json!({ "key": "k", "version": VERSION, "restore_keys": (0..10).map(|i| i.to_string()).collect::<Vec<_>>() })).await;
    assert_eq!((status, r["code"].as_str().unwrap()), (400, "invalid_argument"));
}

#[tokio::test]
async fn a_job_reads_its_refs_and_writes_only_its_own() {
    let c = start().await;
    c.save("main", "deps", b"main").await;
    assert!(c.find("feature", "deps", &[]).await.is_some(), "a branch reads the default branch's");
    c.save("feature", "only-feature", b"feature").await;
    assert!(c.find("main", "only-feature", &[]).await.is_none(), "not the other way round");
    // The key is free in the branch's own scope.
    c.save("feature", "deps", b"feature").await;
    let (_, url) = c.find("feature", "deps", &[]).await.unwrap();
    assert_eq!(c.get(&url, None).await.1, b"feature");

    // A fork's pull request reads main's, and nobody else reads what it writes: not even a trusted
    // job that names its ref.
    assert!(c.find("fork", "deps", &[]).await.is_some());
    c.save("fork", "poison", b"fork").await;
    assert!(c.find("fork", "poison", &[]).await.is_some());
    for other in ["main", "feature", "nosy"] {
        assert!(c.find(other, "poison", &["poi"]).await.is_none(), "{other}");
    }
    let (status, r) = c.call("nobody", "GetCacheEntryDownloadURL", json!({ "key": "deps", "version": VERSION })).await;
    assert_eq!((status, r["code"].as_str().unwrap()), (401, "unauthenticated"));
}

#[tokio::test]
async fn expired_and_tampered_urls_are_refused() {
    let c = start().await;
    let put = c.reserve("main", "k").await.unwrap();
    let refused = async |url: &str| c.put(url, vec![1], true).await == 403;
    assert!(refused(&put.replace("sig=", "sig=0")).await);
    assert!(refused(put.split('?').next().unwrap()).await, "unsigned");
    let expiry = |url: &str| url.split("se=").nth(1).unwrap().split('&').next().unwrap().to_string();
    let later = put.replace(&format!("se={}", expiry(&put)), "se=99999999999");
    assert!(refused(&later).await, "a longer life");
    c.upload(&put, b"0123456789").await;
    c.finalize("main", "k", 10).await;

    let (_, get) = c.find("main", "k", &[]).await.unwrap();
    assert_eq!(c.get(&get.replace("/10/", "/11/"), None).await.0, 403, "another size");
    assert_eq!(c.get(&get.replace("/part-", "/list-"), None).await.0, 403, "another object");
    // Signed as any node signs it, a second ago. Another job's machine asks: this one's holds the
    // object's address already, which is good for a few minutes.
    let name = get.split("/ci-cache/download/").nth(1).unwrap().split('?').next().unwrap();
    let signed = |expires: i64| {
        let sig = roll_crypto::hmac::sha256(&KEY, format!("ci-cache\nGET\n{name}\n{expires}").as_bytes());
        format!("{}/ci-cache/download/{name}?se={expires}&sig={}", c.at("feature"), hex::encode(sig))
    };
    let now = code_sql::now_ms() / 1000;
    assert_eq!(c.get(&signed(now - 1), None).await.0, 403, "expired");
    assert_eq!(c.get(&signed(now + 60), None).await.0, 200);
    // One method's signature isn't the other's.
    let token = name.split('/').next().unwrap();
    let query = get.split('?').nth(1).unwrap();
    assert!(refused(&format!("{}/ci-cache/upload/{token}?{query}", c.at("main"))).await);
}

#[tokio::test]
async fn an_entry_is_only_what_was_uploaded_and_never_changes() {
    let c = start().await;
    let r = c.finalize("main", "k", 3).await;
    assert_eq!(r["ok"], false, "never reserved: {r}");
    let url = c.reserve("main", "k").await.unwrap();
    let r = c.finalize("main", "k", 3).await;
    assert_eq!((r["ok"].as_bool().unwrap(), r["message"].as_str().unwrap()), (false, "nothing was uploaded for this cache entry"));
    let list = block_list([block_id(0)].iter());
    assert_eq!(c.put(&format!("{url}&comp=blocklist"), list, false).await, 400, "a block nobody sent");
    c.upload(&url, b"abc").await;
    assert_eq!(c.finalize("main", "k", 4).await["ok"], false);
    assert!(c.find("main", "k", &[]).await.is_none(), "not found before it's finalized");
    // BuildKit sends the size as a number, and a lost answer is asked for again.
    let body = json!({ "key": "k", "version": VERSION, "size_bytes": 3 });
    let first = c.call("main", "FinalizeCacheEntryUpload", body.clone()).await.1;
    assert_eq!(first["ok"], true);
    assert_eq!(c.call("main", "FinalizeCacheEntryUpload", body).await.1, first);
    assert_eq!(c.put(&url, b"xyz".to_vec(), true).await, 409);
    assert_eq!(c.put(&format!("{url}&comp=block&blockid={}", encode(&block_id(0))), vec![1], false).await, 409);
    let asks = |name: &str, method: &str, more: serde_json::Value| {
        let (query, method) = (name.split_once('?').unwrap(), method.to_string());
        let (name, q) = (query.0.split("load/").nth(1).unwrap(), query.1.replace("se=", "").replace("&sig=", " "));
        let (se, sig) = q.split_once(' ').unwrap();
        let mut body = json!({ "method": method, "name": name, "se": se.parse::<i64>().unwrap(), "sig": sig });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let sent = c.http.post(format!("{}/v1/code/ci/actions/ci-cache/open", c.url)).json(&body).send();
        async { sent.await.unwrap().status().as_u16() }
    };
    let (_, get) = c.find("main", "k", &[]).await.unwrap();
    assert_eq!(c.get(&get, None).await.1, b"abc");

    // What a machine may ask with a URL: its entry's objects, by names that stay in it.
    assert_eq!(asks(&get, "GET", json!({ "get": ["part-0"] })).await, 200);
    assert_eq!(asks(&get, "GET", json!({ "get": ["../other/part-0"] })).await, 400);
    assert_eq!(asks(&get, "GET", json!({ "put": ["part-0"] })).await, 400, "a download URL writes nothing");
    let next = c.reserve("main", "next").await.unwrap();
    assert_eq!(asks(&next, "PUT", json!({ "get": ["part-0"] })).await, 400, "an upload URL reads nothing");
    assert_eq!(asks(&next, "PUT", json!({ "done": { "object": "part-0", "size": 7 } })).await, 400, "bytes that aren't there");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_many_savers_wins() {
    let c = std::sync::Arc::new(start().await);
    let savers: Vec<_> = (0..40)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { c.reserve("main", "same").await })
        })
        .collect();
    let mut won = Vec::new();
    for s in savers {
        won.extend(s.await.unwrap());
    }
    assert_eq!(won.len(), 1);
    c.upload(&won[0], b"x").await;
    assert_eq!(c.finalize("main", "same", 1).await["ok"], true);
    assert!(c.reserve("main", "same").await.is_none(), "and once it's there");
}

#[tokio::test]
async fn a_sweep_deletes_the_bytes_of_an_abandoned_upload() {
    let c = start().await;
    let url = c.reserve("main", "lost").await.unwrap();
    for i in 0..3 {
        assert_eq!(c.put(&format!("{url}&comp=block&blockid={}", encode(&block_id(i))), bytes(10), false).await, 201);
    }
    c.save("main", "kept", b"kept").await;
    let kept = c.blobs.keys().len();
    assert!(kept >= 4, "{kept}");
    assert_eq!((c.service.sweep().await.unwrap(), c.blobs.keys().len()), (0, kept));
    let hour_ago = code_sql::now_ms() - 3_600_000;
    c.db.execute("UPDATE ci_cache_entries SET created_at = ?", [hour_ago]).unwrap();
    assert_eq!((c.service.sweep().await.unwrap(), c.blobs.keys().len()), (1, 1));
    assert_eq!(c.put(&url, vec![1], true).await, 409, "too late");
    assert!(c.find("main", "kept", &[]).await.is_some());
    assert!(c.reserve("main", "lost").await.is_some(), "the key is free again");
}
