//! roll storage in process for the layer cache's tests: a store on a temporary directory, its S3
//! API on a loopback port, and its control routes called as rolld calls them (the operator's
//! account, `layer_cache::StorageControl`).

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use std::sync::Arc;
use tower::ServiceExt;

pub struct Storage {
    /// `http://127.0.0.1:<port>`: its S3 API.
    pub s3: String,
    pub routes: axum::Router,
    _dir: tempfile::TempDir,
}

pub async fn start() -> Storage {
    let dir = tempfile::tempdir().unwrap();
    let backend = s3_store::from_config(&pg_storage::StorageConfig::Local(dir.path().join("blobs")), Some("STANDARD")).await.unwrap();
    let store = s3_store::Store::open(s3_store::StoreConfig::new(dir.path().join("meta")).manual(), backend).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3 = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let server = s3_server::Server::new(store.clone(), s3_server::Config { spool_dir: dir.path().to_path_buf(), ..Default::default() });
    tokio::spawn(async move { s3_server::serve(listener, server).await.unwrap() });
    let control = s3_control::Control::new(store, s3_control::ControlConfig::local(s3.clone())).await.unwrap();
    Storage { s3, routes: s3_control::api::router(control), _dir: dir }
}

impl Storage {
    pub fn control(&self) -> Arc<dyn apps_control::layer_cache::StorageControl> {
        Arc::new(Routes(self.routes.clone()))
    }
}

struct Routes(axum::Router);

#[async_trait::async_trait]
impl apps_control::layer_cache::StorageControl for Routes {
    async fn call(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> anyhow::Result<(u16, serde_json::Value)> {
        let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
        let resp = self.0.clone().oneshot(Request::builder().method(method).uri(path).header("content-type", "application/json").body(body)?).await?;
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await?.to_bytes();
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)))
    }
}
