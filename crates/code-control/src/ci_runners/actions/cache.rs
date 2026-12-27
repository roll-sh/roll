//! The cache of GitHub jobs on roll's machines (`crates/ci-cache`): who a job is to it, where its
//! bytes are, and its routes. A job reaches it through its own machine, which has the job's token
//! here; GitHub's token for the job never comes.

use super::store::{Reach, Runner, State};
use crate::{Code, Error};
use async_trait::async_trait;
use axum::Router;
use axum::extract::{Request, State as Ax};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ci_cache::{Blobs, ByteStream, CacheService, Scope, SqlIndex};
use futures::StreamExt;
use pg_storage::Objects;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

/// How long a job's first call waits for GitHub to say what its run is.
const SCOPE_WAIT: Duration = Duration::from_secs(20);

struct Store(Objects);

#[async_trait]
impl Blobs for Store {
    async fn put(&self, key: &str, body: ByteStream) -> anyhow::Result<()> {
        let reader = tokio_util::io::StreamReader::new(body.map(|c| c.map_err(std::io::Error::other)));
        self.0.upload(key, reader).await?;
        Ok(())
    }

    async fn get(&self, key: &str, range: Option<Range<u64>>) -> anyhow::Result<Option<ByteStream>> {
        Ok(self.0.get_stream(key, range).await?.map(|(s, _)| s))
    }

    async fn total(&self, prefix: &str) -> anyhow::Result<u64> {
        Ok(self.0.list(prefix).await?.iter().map(|(_, size)| size).sum())
    }

    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        self.0.delete_prefix(prefix).await?;
        Ok(())
    }

    async fn signed(&self, put: bool, key: &str, ttl: Duration) -> anyhow::Result<Option<String>> {
        if put { self.0.signed_put(key, ttl).await } else { self.0.signed_get(key, ttl).await }
    }
}

impl Code {
    /// The cache, once it can be: its URLs are signed with a key made from ROLL_SECRET_KEY.
    pub(super) fn actions_cache(&self) -> Option<CacheService> {
        let (a, cfg) = self.actions()?;
        if let Some(c) = a.cache.get() {
            return Some(c.clone());
        }
        let key = roll_crypto::hmac::sha256(self.config.review.secret_key.as_ref()?.current().as_bytes(), b"roll-ci-cache-urls-v1");
        let index = SqlIndex::open(self.db.sql().clone()).inspect_err(|e| tracing::warn!(error = %e, "the CI cache's index")).ok()?;
        let store = Store(cfg.cache.as_ref().map_or_else(|| self.objects.clone(), |c| c.0.clone()));
        let made = CacheService::new(Arc::new(index), Arc::new(store), key, &format!("{}/v1/code/ci/actions", cfg.api.trim_end_matches('/')));
        Some(a.cache.get_or_init(|| made).clone())
    }

    /// Bytes of an owner's cache kept now.
    pub(super) async fn actions_cached(&self, owner_id: &str) -> u64 {
        match self.actions_cache() {
            Some(c) => c.usage(owner_id).await.unwrap_or_default(),
            None => 0,
        }
    }
}

/// `/v1/code/ci/actions/cache/…` for a machine's token, and `/v1/code/ci/actions/ci-cache/…` for a
/// signed URL.
pub(super) fn routes(code: &Arc<Code>) -> Router<Arc<Code>> {
    let Some(cache) = code.actions_cache() else { return Router::new() };
    let calls = cache.rpc().layer(axum::middleware::from_fn_with_state(code.clone(), identify));
    Router::new().nest_service("/v1/code/ci/actions/cache", calls).nest_service("/v1/code/ci/actions", cache.objects())
}

async fn identify(Ax(code): Ax<Arc<Code>>, mut req: Request, next: Next) -> Response {
    // Only the headers: a request's body can't be shared across an await.
    match scope(&code, req.headers()).await {
        Ok(scope) => {
            req.extensions_mut().insert(scope);
            next.run(req).await
        }
        Err(e) => e.into_response(),
    }
}

async fn scope(code: &Code, headers: &HeaderMap) -> crate::Result<Scope> {
    let token = crate::ci_runners::api::bearer(headers).filter(|t| t.starts_with("rlca_")).ok_or(Error::Unauthorized)?;
    let hash = crate::hash_token(token);
    let until = std::time::Instant::now() + SCOPE_WAIT;
    loop {
        let r = super::store::by_hash(code.db.sql(), &hash)?.ok_or(Error::Unauthorized)?;
        if let Some(s) = of(&r) {
            return Ok(s);
        }
        if std::time::Instant::now() >= until {
            // The toolkit tries again, and at last goes on without.
            return Err(Error::Unavailable("what this job may reach isn't known yet".into()));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn of(r: &Runner) -> Option<Scope> {
    let reach: Reach = serde_json::from_str(r.scope.as_deref()?).ok()?;
    (r.state == State::Busy).then(|| Scope { owner: r.owner_id.clone(), repo: r.repo.clone().unwrap_or_default().to_ascii_lowercase(), write: reach.write, read: reach.read, trusted: reach.trusted })
}
