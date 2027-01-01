//! What the git server needs from storage. code-control implements this over code-store; the
//! tests implement it in memory.

use crate::cost::Cost;
use crate::object::{CommitInfo, Kind, Object, ObjectId, parse_commit};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Credentials from HTTP auth. `Authorization: Basic` gives a username and password;
/// `Authorization: Bearer <token>` gives an empty username and the token as password.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    /// The host authorized this request already ([`Vouched`]): `username` is who it says the
    /// caller is, and there's no password to check.
    pub vouched: bool,
}

/// In a request's extensions when the host decided the request itself (rolld's gate, for a scoped
/// token): the caller's name. Set only by the host, never from the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vouched(pub String);

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("username", &self.username).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ref {
    pub name: String,
    pub oid: ObjectId,
    /// For annotated tags: the object the tag finally points at.
    pub peeled: Option<ObjectId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefList {
    /// What `HEAD` points at, e.g. `refs/heads/main`. It may name a ref that doesn't exist yet
    /// (an empty repository).
    pub head: Option<String>,
    pub refs: Vec<Ref>,
}

impl RefList {
    pub fn get(&self, name: &str) -> Option<&Ref> {
        self.refs.iter().find(|r| r.name == name)
    }

    /// The commit `HEAD` resolves to.
    pub fn head_oid(&self) -> Option<ObjectId> {
        self.head.as_deref().and_then(|h| self.get(h)).map(|r| r.oid)
    }
}

/// Partial-clone filters (`git clone --filter=…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Filter {
    /// `blob:none`
    BlobNone,
    /// `blob:limit=<n>`: omit blobs larger than n bytes.
    BlobLimit(u64),
    /// `tree:0`: commits (and tags) only.
    TreeNone,
}

impl Filter {
    pub fn parse(spec: &str) -> Option<Self> {
        if spec == "blob:none" {
            return Some(Filter::BlobNone);
        }
        if spec == "tree:0" {
            return Some(Filter::TreeNone);
        }
        let n = spec.strip_prefix("blob:limit=")?;
        let (digits, mult) = match n.as_bytes().last()? {
            b'k' | b'K' => (&n[..n.len() - 1], 1u64 << 10),
            b'm' | b'M' => (&n[..n.len() - 1], 1 << 20),
            b'g' | b'G' => (&n[..n.len() - 1], 1 << 30),
            _ => (n, 1),
        };
        Some(Filter::BlobLimit(digits.parse::<u64>().ok()?.checked_mul(mult)?))
    }

    pub fn spec(&self) -> String {
        match self {
            Filter::BlobNone => "blob:none".into(),
            Filter::BlobLimit(n) => format!("blob:limit={n}"),
            Filter::TreeNone => "tree:0".into(),
        }
    }
}

/// What a client asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FetchRequest {
    /// Objects the client wants: usually commits, but any object (lazy fetches of a partial
    /// clone want blobs directly).
    pub wants: Vec<ObjectId>,
    /// Objects the client says it has. May include ids the server doesn't know.
    pub haves: Vec<ObjectId>,
    /// `deepen <n>`: only this many commits from each want.
    pub depth: Option<u32>,
    /// `deepen-relative`: `depth` counts from the client's shallow boundary instead of the
    /// wants (`git fetch --deepen=<n>`).
    pub deepen_relative: bool,
    /// Commits the client's history is cut at (it has them, but not their parents).
    pub client_shallow: Vec<ObjectId>,
    pub filter: Option<Filter>,
}

/// What to send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchPlan {
    /// Every object for the pack, without duplicates.
    pub objects: Vec<ObjectId>,
    /// Commits the client's history will now be cut at.
    pub shallow: Vec<ObjectId>,
    /// Formerly shallow commits whose parents are now included.
    pub unshallow: Vec<ObjectId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    pub name: String,
    /// Zero for a create.
    pub old: ObjectId,
    /// Zero for a delete.
    pub new: ObjectId,
}

impl RefUpdate {
    pub fn is_create(&self) -> bool {
        self.old.is_zero()
    }
    pub fn is_delete(&self) -> bool {
        self.new.is_zero()
    }
}

/// What a push's objects are counted in of the server's memory, for as long as somebody has this.
#[derive(Clone, Default)]
pub struct Counted(#[allow(dead_code)] Option<Arc<Mutex<Box<dyn crate::pack::Meter>>>>);

impl Counted {
    pub(crate) fn by(meter: Box<dyn crate::pack::Meter>) -> Counted {
        Counted(Some(Arc::new(Mutex::new(meter))))
    }
}

impl std::fmt::Debug for Counted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Counted")
    }
}

/// A push.
#[derive(Clone, Debug)]
pub struct ReceiveRequest {
    pub updates: Vec<RefUpdate>,
    /// Every object in the pushed pack, deltas resolved, in pack order (not topological). The
    /// backend checks connectivity: that each new tip's history is complete with what it
    /// already has.
    pub objects: Vec<Object>,
    /// Kept with the objects, wherever they go.
    pub counted: Counted,
    /// All updates succeed or none do (`git push --atomic`).
    pub atomic: bool,
    /// `git push -o <option>`.
    pub options: Vec<String>,
    /// Who pushed, as returned by [`GitBackend::authorize`].
    pub pusher: Option<String>,
    /// The credentials the push came with, for a backend whose credentials allow some refs and
    /// not others (it looks them up again: authorizing said only "may push to this repo").
    pub credentials: Option<Credentials>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefStatus {
    pub name: String,
    /// `Err(reason)` is shown to the git user as `! [remote rejected] … (reason)`. One line.
    pub result: Result<(), String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiveOutcome {
    pub refs: Vec<RefStatus>,
    /// Lines shown to the git user as `remote: …` (conflict details, links to changes).
    pub messages: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("repository not found: {0}")]
    NotFound(String),
    /// Missing or bad credentials; git prompts for them.
    #[error("authentication required")]
    Unauthorized,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("{0}")]
    Invalid(String),
    /// It can't be told just now, whoever asks: git's credential helpers forget a login that is refused, and this isn't that.
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type GitResult<T> = Result<T, GitError>;

#[async_trait]
pub trait GitBackend: Send + Sync {
    /// Checks access to `repo` and returns the caller's identity (passed to `receive`).
    async fn authorize(&self, repo: &str, credentials: Option<&Credentials>, access: Access) -> GitResult<Option<String>>;

    async fn refs(&self, repo: &str) -> GitResult<RefList>;

    /// Commits the repo has that no ref may name any more, for whoever pushes: git leaves out what comes before those it has too. A client
    /// that fetched a branch which has moved since would send the whole history otherwise.
    async fn passed(&self, _repo: &str) -> GitResult<Vec<ObjectId>> {
        Ok(Vec::new())
    }

    /// An object by id, or `None` if the repository doesn't have it.
    async fn read_object(&self, repo: &str, oid: &ObjectId) -> GitResult<Option<Object>>;

    /// Many objects; the server asks in batches while it streams a pack. Override to fetch in
    /// parallel. Return a nonempty prefix. A speculative read (limit set) must
    /// fit its reservation and may return nothing if the first object is too big.
    async fn read_objects(&self, repo: &str, oids: &[ObjectId], limit: Option<u64>) -> GitResult<Vec<Option<Object>>> {
        let mut out = Vec::with_capacity(oids.len());
        let mut left = limit.unwrap_or(u64::MAX);
        for oid in oids {
            let object = self.read_object(repo, oid).await?;
            let n = object.as_ref().map_or(0, |o| o.data.len() as u64);
            if n > left { break; }
            left -= n;
            out.push(object);
        }
        Ok(out)
    }

    /// The headers of commit `id`, and of up to `most` with those before it, as a walk comes to them. None if it's no commit of the
    /// repo's. A store answers many in one lookup.
    async fn line_of(&self, repo: &str, id: &ObjectId, _most: usize) -> GitResult<Vec<(ObjectId, CommitInfo)>> {
        let Some(o) = self.read_object(repo, id).await?.filter(|o| o.kind == Kind::Commit) else { return Ok(Vec::new()) };
        Ok(vec![(*id, headers(id, &o.data)?)])
    }

    /// Those of `oids` that are folders of the repo's, as long as all of them together have no more than `most` bytes. A store answers many
    /// in one lookup.
    async fn trees(&self, repo: &str, oids: &[ObjectId], most: u64) -> GitResult<HashMap<ObjectId, bytes::Bytes>> {
        let (mut trees, mut left) = (HashMap::new(), most);
        for oid in oids {
            if let Some(o) = self.read_object(repo, oid).await?.filter(|o| o.kind == Kind::Tree) {
                let Some(l) = left.checked_sub(o.data.len() as u64) else { break };
                left = l;
                trees.insert(*oid, o.data);
            }
        }
        Ok(trees)
    }

    /// What those of `oids` are that the repo has. A store answers many in one lookup.
    async fn kinds(&self, repo: &str, oids: &[ObjectId]) -> GitResult<HashMap<ObjectId, Kind>> {
        let mut kinds = HashMap::new();
        for oid in oids {
            if let Some(o) = self.read_object(repo, oid).await? {
                kinds.insert(*oid, o.kind);
            }
        }
        Ok(kinds)
    }

    /// How large those of `oids` are that are blobs of the repo's. A store knows it without reading them.
    async fn blob_sizes(&self, repo: &str, oids: &[ObjectId]) -> GitResult<HashMap<ObjectId, u64>> {
        let mut sizes = HashMap::new();
        for oid in oids {
            if let Some(o) = self.read_object(repo, oid).await?.filter(|o| o.kind == Kind::Blob) {
                sizes.insert(*oid, o.data.len() as u64);
            }
        }
        Ok(sizes)
    }

    /// Which objects a fetch sends. The default walks commits and trees through `read_object`
    /// ([`crate::walk::plan_fetch`]); a store with generation numbers and per-changeset file
    /// lists can answer without reading trees.
    async fn plan_fetch(&self, repo: &str, req: &FetchRequest, cost: &Cost) -> GitResult<FetchPlan> {
        crate::walk::plan_fetch(self, repo, req, cost).await
    }

    /// Whether planning `req` is known to take long before it's planned ([`Cost::is_long`]), at the cost of a question or two: it waits for
    /// another place then than what doesn't. `false` doesn't say that it's quick.
    async fn takes_long(&self, _repo: &str, _req: &FetchRequest) -> GitResult<bool> {
        Ok(false)
    }

    /// After planning, remove only ids supplied by a self-contained stream of
    /// pack entries. A miss or error must leave the plan unchanged.
    async fn stored_entries(
        &self, _repo: &str, _req: &FetchRequest, _objects: &mut Vec<ObjectId>, _lease: &std::sync::Arc<crate::Lease>,
    ) -> anyhow::Result<Option<futures::stream::BoxStream<'static, anyhow::Result<bytes::Bytes>>>> {
        Ok(None)
    }

    /// Optional Git-compressed entries for the exact remainder after shared
    /// and node-local reuse. No header, trailer or bases outside this set.
    async fn compact_entries(
        &self, _repo: &str, _objects: &[ObjectId], _lease: &std::sync::Arc<crate::Lease>,
    ) -> anyhow::Result<Option<tokio::io::Take<tokio::fs::File>>> {
        Ok(None)
    }

    /// Applies a push. Rejections go in the outcome; `Err` fails the whole push.
    async fn receive(&self, repo: &str, req: ReceiveRequest) -> GitResult<ReceiveOutcome>;
}

/// The headers of commit `id`, from its data.
pub fn headers(id: &ObjectId, data: &[u8]) -> GitResult<CommitInfo> {
    parse_commit(data).map_err(|e| GitError::Internal(anyhow::anyhow!("{id}: {e}")))
}
