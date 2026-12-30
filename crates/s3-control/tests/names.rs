//! A request keeps to the bucket that it found first by a name (`s3_store::named`): `/v1/storage`.

use futures::StreamExt;
use s3_control::{Control, ControlConfig};
use s3_store::{ListQuery, Store, StoreConfig};
use serde_json::{Value, json};
use std::sync::Arc;

async fn start() -> (String, Arc<Store>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreConfig::new(dir.path().join("meta")).manual(), s3_store::test_backend("control-names").await).await.unwrap();
    let mut cfg = s3_server::Config { spool_dir: dir.path().to_path_buf(), ..Default::default() };
    cfg.notify.webhook_allow_private = true;
    let server = s3_server::Server::new(store.clone(), cfg);
    let control = Control::new(store.clone(), ControlConfig::local("http://127.0.0.1:1")).await.unwrap();
    control.set_notifier(server.notifier.clone());
    control.set_server(server);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/storage/buckets", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, s3_control::api::router(control).layer(axum::Extension(roll_auth::Unheld))).await.unwrap() });
    (url, store, dir)
}

/// `name` goes, and another account makes a bucket of that name.
async fn takes_over(store: &Store, name: &str) {
    store.delete_bucket(name, true).await.unwrap();
    let other = store.create_account(&format!("other-{name}"), None).await.unwrap();
    store.create_bucket_in(&other.id, name, Default::default()).await.unwrap();
}

#[tokio::test]
async fn a_slow_upload_ends_with_its_bucket() {
    let (url, store, _dir) = start().await;
    store.create_bucket("slow-ctl", Default::default()).await.unwrap();
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    let rest = futures::stream::once(async move {
        wait.await.unwrap();
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"mine"))
    });
    let body = reqwest::Body::wrap_stream(futures::stream::iter([Ok(bytes::Bytes::from_static(b"mine"))]).chain(rest));
    let put = tokio::spawn(reqwest::Client::new().put(format!("{url}/slow-ctl/upload?key=k")).header("content-length", "8").body(body).send());
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    takes_over(&store, "slow-ctl").await;
    go.send(()).unwrap();
    let r = put.await.unwrap().unwrap();
    let there = store.list_objects("slow-ctl", &ListQuery { max_keys: 10, ..Default::default() }).unwrap().objects.len();
    assert_eq!((r.status().as_u16(), there), (404, 0), "{}", r.text().await.unwrap());
}

/// The settings of one PATCH, whose webhook is called between its check and its writes.
#[tokio::test]
async fn a_patch_ends_with_its_bucket() {
    let (url, store, _dir) = start().await;
    store.create_bucket("patched", Default::default()).await.unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook = format!("http://{}/hook", l.local_addr().unwrap());
    let s = store.clone();
    let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = called.clone();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move || {
            let (s, calls) = (s.clone(), calls.clone());
            async move {
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    takes_over(&s, "patched").await;
                }
            }
        }),
    );
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let patch = json!({
        "public": true,
        "tags": { "whose": "mine" },
        "notifications": { "configurations": [{ "id": "hook", "destination": format!("arn:roll:webhook:{hook}"), "events": ["s3:ObjectCreated:*"] }] },
    });
    let r = reqwest::Client::new().patch(format!("{url}/patched")).json(&patch).send().await.unwrap();
    let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
    assert_eq!(called.load(std::sync::atomic::Ordering::SeqCst), 1, "{status} {text}");
    let b = store.bucket("patched").unwrap();
    let sends = store.notifications("patched").unwrap().map_or(0, |n| n.configurations.len());
    let got: (bool, usize, usize, u16) = (b.public, store.bucket_tags("patched").unwrap().len(), sends, status);
    assert_eq!(got, (false, 0, 0, 404), "{text}");
    let _: Value = serde_json::from_str(&text).unwrap();
}
