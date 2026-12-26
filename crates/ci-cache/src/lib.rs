//! The GitHub Actions cache service, v2, for jobs on roll's own machines, so that `actions/cache`,
//! `Swatinem/rust-cache`, BuildKit's `type=gha` and sccache work unchanged.
//!
//! - [`CacheService::rpc`]: the three Twirp calls (`rpc.rs`). Whoever mounts it authenticates the
//!   job and puts its [`Scope`] in the request's extensions; this crate never reads a token.
//! - The archives' bytes don't come here. The job's own machine serves the upload and download
//!   URLs, as Azure Blob Storage does (`ci_runner::actions`), and [`CacheService::objects`] hands it
//!   URLs at the object store for an archive's parts (`objects.rs`). No authentication in front, no
//!   state behind: any node with the same key, index and store answers any of them.
//! - [`Index`] is what's cached, [`Blobs`] is where the bytes are.
//! - [`CacheService::sweep`] drops what's over an owner's limit, unused or never finished. Run it
//!   about once a minute, on one node.
//!
//! An entry's objects all live under `ci-cache/<token>/`, a random token per reservation, so
//! dropping an entry is dropping a prefix.

mod blobs;
mod index;
mod objects;
mod rpc;
mod sign;

pub use blobs::{Blobs, ByteStream, MemoryBlobs};
pub use index::{EntryKey, Finalized, Hit, Index, Lookup, Retired, SqlIndex};

use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;

/// Kept per owner; past it, the least recently used entries go.
pub const OWNER_BYTES: u64 = 100_000_000_000;
/// The largest entry (the toolkit's `CacheFileSizeLimit`).
pub const MAX_ENTRY_BYTES: u64 = 10 << 30;
/// The most parts in one entry: [`MAX_ENTRY_BYTES`] in the 1 MiB blocks BuildKit sends, and room.
pub const MAX_BLOCKS: usize = 16_384;
/// An entry nothing restored for this long goes.
pub const UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);
/// A reservation never finalized goes after this.
pub const RESERVED: Duration = Duration::from_secs(3600);
/// `last used` is written at most this often per entry.
pub const TOUCH_EVERY: Duration = Duration::from_secs(3600);
/// How long an upload URL starts requests. With [`BODY_DEADLINE`], nothing is still being written
/// when a reservation goes.
pub const UPLOAD_URL: Duration = Duration::from_secs(50 * 60);
/// The longest one upload request may take to send its body.
pub const BODY_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// How long a download URL starts requests, and so how long a dropped entry's bytes stay readable.
pub const DOWNLOAD_URL: Duration = Duration::from_secs(30 * 60);

/// Who a job is to the cache, decided by whoever mounts [`CacheService::rpc`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub owner: String,
    pub repo: String,
    /// The ref whose entries the job writes, and reads first.
    pub write: String,
    /// The refs it reads after its own, in order: the base branch, then the default branch.
    pub read: Vec<String>,
    /// `false` for a fork's pull request: what it writes is kept apart, so that no trusted job
    /// reads it, whatever refs that job names. `write` must then name that pull request alone.
    pub trusted: bool,
}

impl Scope {
    /// The namespace this job writes in.
    fn writes(&self) -> String {
        match self.trusted {
            true => trusted(&self.write),
            false => format!("untrusted:{}", self.write),
        }
    }

    /// The namespaces it reads, in order.
    fn reads(&self) -> Vec<String> {
        let mut out = vec![self.writes()];
        for r in &self.read {
            let r = trusted(r);
            if !out.contains(&r) {
                out.push(r);
            }
        }
        out
    }
}

fn trusted(r: &str) -> String {
    format!("trusted:{r}")
}

/// The service. Cheap to clone.
#[derive(Clone)]
pub struct CacheService(Arc<Inner>);

struct Inner {
    index: Arc<dyn Index>,
    blobs: Arc<dyn Blobs>,
    signer: sign::Signer,
    public_url: String,
}

impl CacheService {
    /// `signing_key` signs transfer URLs: the same on every node. `public_url` is where jobs reach
    /// [`CacheService::objects`], such as `https://cache.example.com`.
    pub fn new(index: Arc<dyn Index>, blobs: Arc<dyn Blobs>, signing_key: [u8; 32], public_url: &str) -> CacheService {
        let public_url = public_url.trim_end_matches('/').to_string();
        CacheService(Arc::new(Inner { index, blobs, signer: sign::Signer::new(signing_key), public_url }))
    }

    /// `/twirp/github.actions.results.api.v1.CacheService/…`. Every request needs a [`Scope`]
    /// extension (401 without) and says where its machine serves transfers
    /// ([`agent_proto::ci::CACHE_AT`]).
    pub fn rpc(&self) -> axum::Router {
        rpc::router(self.clone())
    }

    /// `/ci-cache/open` and, for a store that signs no URLs, `/ci-cache/object/…`. Put no
    /// authentication and no body limit in front.
    pub fn objects(&self) -> axum::Router {
        objects::router(self.clone())
    }

    /// The bytes kept for `owner`, for billing.
    pub async fn usage(&self, owner: &str) -> anyhow::Result<u64> {
        let owner = owner.to_string();
        self.index(move |i| i.usage(&owner)).await
    }

    /// Drop what's over its owner's limit, unused or never finalized, and delete the bytes of what
    /// was dropped. Returns how many entries' bytes went. Safe to run anywhere at any time; an
    /// entry whose bytes can't be deleted now is tried again by the next run.
    pub async fn sweep(&self) -> anyhow::Result<usize> {
        const AT_ONCE: usize = 16;
        let now = code_sql::now_ms();
        self.index(move |i| i.retire(now)).await?;
        let (mut after, mut gone) = (0, 0);
        loop {
            let batch = self.index(move |i| i.retired(now, after)).await?;
            let Some(last) = batch.last() else { return Ok(gone) };
            after = last.id;
            let deleted = futures::stream::iter(batch).map(|entry| async move {
                match self.0.blobs.delete_prefix(&prefix(&entry.token)).await {
                    Ok(()) => Some(entry.id),
                    Err(e) => {
                        tracing::warn!(error = %e, entry = entry.id, "ci cache: deleting an entry's bytes failed (tried again by the next sweep)");
                        None
                    }
                }
            });
            let ids: Vec<i64> = deleted.buffer_unordered(AT_ONCE).filter_map(|id| async move { id }).collect().await;
            gone += ids.len();
            self.index(move |i| i.forget(&ids)).await?;
        }
    }

    /// Run `f` on the index, off the async threads: it blocks on the database.
    async fn index<T: Send + 'static>(&self, f: impl FnOnce(&dyn Index) -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
        let index = self.0.index.clone();
        tokio::task::spawn_blocking(move || f(&*index)).await?
    }
}

/// Where an entry's objects live.
fn prefix(token: &str) -> String {
    format!("ci-cache/{token}/")
}

/// A name nobody guesses or repeats.
fn random_name() -> String {
    hex::encode(roll_crypto::random_array::<16>())
}
