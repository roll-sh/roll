//! Snapshot repositories' credential references (`roll://ENV/KEY`, `search_es::secret_refs`):
//! who may write one, and who resolves it. rolld installs roll secrets'
//! ([`Control::set_secrets`](crate::Control::set_secrets)); this names who is asking.
//!
//! **Writing.** Only [`Control::put_repository`](crate::Control::put_repository)
//! (`PUT /v1/search/clusters/{id}/repositories/{name}`) takes references, from a caller roll
//! secrets lets reveal each one ([`ResourceSecrets::may_write`], roll secrets' `bind_ref`), and records
//! the caller as their maker. The cluster's own endpoint refuses them.
//!
//! **Resolving.** For the cluster's id (bound when the node loads it: a name can be reused after
//! a delete), as its maker: every resolve and digest re-checks that the
//! maker still may reveal what the reference names (roll secrets' `resolve_as`/`digest_as`). A branch
//! (anything with a parent) is a copy its project never vetted: it asks as the cluster it came
//! from (the root of its line, the one a canvas holds) and as an untrusted copy, so roll secrets
//! never gives it a protected environment or a sensitive key, whoever made the reference. A
//! cluster restored after a delete keeps its id and owner, so it stays trusted. Without roll
//! secrets installed (dev nodes, tests) every reference is refused.

use crate::store::Store;
use async_trait::async_trait;
pub use search_es::secret_refs::Revealed;
use search_es::secret_refs::SecretRefs;
use std::sync::{Arc, OnceLock};

/// The cluster asking, as roll secrets sees it, and who wrote the reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The cluster's id (`srch_…`), or for a branch its line's root's.
    pub id: String,
    /// A branch: an untrusted copy.
    pub copy: bool,
    /// The reference's maker, a roll principal (`operator`, `usr_…`, `token:…`); empty while
    /// one is being written.
    pub maker: String,
}

/// Who is writing a reference: what rolld's gate put on the request (roll secrets makes its
/// `Caller` of it).
#[derive(Clone, Debug, Default)]
pub struct Who {
    pub operator: bool,
    pub user: Option<roll_auth::SignedIn>,
    pub grant: Option<roll_auth::Grant>,
    /// The request came through roll's MCP server ([`roll_auth::mcp::through_mcp_server`]): roll
    /// secrets never lets it use a person's approved reveal.
    pub mcp: bool,
}

impl Who {
    pub fn of(ext: &axum::http::Extensions) -> Who {
        Who { operator: roll_auth::Operator::on(ext), user: ext.get::<roll_auth::SignedIn>().cloned(), grant: roll_auth::Grant::on(ext).cloned(), mcp: roll_auth::mcp::through_mcp_server(ext) }
    }
}

/// Why a reference can't be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The caller may not reveal what it names (HTTP 403).
    Forbidden(String),
    /// It can't be used here at all: not a reference, no project standing for the cluster, no
    /// such key (HTTP 400).
    Invalid(String),
    /// Not now: a key changed since it was read, or the write would wait for an approval (HTTP
    /// 409).
    Conflict(String),
    /// It waits on another person's approval (roll secrets' approved reveals; HTTP 403 with the
    /// approval's `code` and what to ask with).
    ApprovalRequired(Box<roll_auth::approval::Approval>),
}

impl Refused {
    /// Why, whatever the kind.
    pub fn message(&self) -> &str {
        match self {
            Refused::Forbidden(m) | Refused::Invalid(m) | Refused::Conflict(m) => m,
            Refused::ApprovalRequired(a) => &a.why,
        }
    }

    /// This refusal with `what` it was about (a reference) in front of its message.
    pub fn about(self, what: &str) -> Refused {
        match self {
            Refused::Forbidden(m) => Refused::Forbidden(format!("{what}: {m}")),
            Refused::Invalid(m) => Refused::Invalid(format!("{what}: {m}")),
            Refused::Conflict(m) => Refused::Conflict(format!("{what}: {m}")),
            Refused::ApprovalRequired(a) => Refused::ApprovalRequired(Box::new(a.about(what))),
        }
    }
}

impl From<Refused> for crate::control::ControlError {
    fn from(e: Refused) -> Self {
        use crate::control::ControlError;
        match e {
            Refused::Forbidden(m) => ControlError::Forbidden(m),
            Refused::Invalid(m) => ControlError::Invalid(m),
            Refused::Conflict(m) => ControlError::Conflict(m),
            Refused::ApprovalRequired(a) => ControlError::ApprovalRequired(a),
        }
    }
}

/// Where a cluster's admin password goes in roll secrets (`POST …/password` with `secret`): a
/// key of an environment of the project whose canvas holds the cluster.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoreTo {
    pub environment: String,
    pub key: String,
    /// The folder (`/` when absent).
    #[serde(default = "root")]
    pub path: String,
    /// The secret's tags, as the caller chooses (`sensitive` stops reveals and keeps `roll run`).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// The project (`prj_…` or its name), when more than one stands for the cluster.
    #[serde(default)]
    pub project: Option<String>,
}

fn root() -> String {
    "/".into()
}

/// What [`ResourceSecrets::store_target`] found: the project, and the key's version then (0: it
/// doesn't exist yet), which the write is checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreTarget {
    pub project: String,
    pub version: i64,
}

/// roll secrets for a [`Holder`] (rolld's: `Secrets::bind_ref`, `resolve_as`,
/// `digest_as`, as the stored maker). Errors say why, never with a value.
#[async_trait]
pub trait ResourceSecrets: Send + Sync {
    /// Whether `who` may write `reference` for the cluster: they may reveal what it names. Their
    /// principal, kept as the maker.
    async fn may_write(&self, who: &Who, holder: &Holder, reference: &str) -> Result<String, Refused>;
    /// The value, for the maker (who must still be able to reveal it).
    async fn resolve(&self, holder: &Holder, reference: &str) -> Result<Revealed, String>;
    /// The digest, under the same check.
    async fn digest(&self, holder: &Holder, reference: &str) -> Result<String, String>;
    /// Whether `who` may write `value` (the password about to be set) at `to` directly (no change
    /// request), in the project whose canvas holds the cluster: checked before a rotation, so a
    /// refused store changes no password.
    async fn store_target(&self, _who: &Who, _holder: &Holder, _to: &StoreTo, _value: &Revealed) -> Result<StoreTarget, Refused> {
        Err(Refused::Invalid("roll secrets can't store a cluster's password on this node".into()))
    }
    /// Writes `value` at `to` as `who`, if the key is still at `target`'s version.
    async fn store(&self, _who: &Who, _holder: &Holder, _to: &StoreTo, _target: &StoreTarget, _value: Revealed) -> Result<i64, Refused> {
        Err(Refused::Invalid("roll secrets can't store a cluster's password on this node".into()))
    }
}

/// How many parents a branch's line is followed up (branches of branches).
const MAX_DEPTH: usize = 64;

/// The node's resolver: clusters by name from the catalog, then roll secrets.
pub(crate) struct CatalogRefs {
    pub(crate) store: Arc<Store>,
    pub(crate) secrets: OnceLock<Arc<dyn ResourceSecrets>>,
}

impl CatalogRefs {
    /// `cluster`: its id (a name, on a node outside roll's control plane, matches no id).
    pub(crate) async fn holder(&self, cluster: &str, maker: &str) -> Result<(Holder, Arc<dyn ResourceSecrets>), String> {
        let secrets = self.secrets.get().cloned().ok_or("roll secrets isn't available on this node")?;
        let fail = |e: anyhow::Error| format!("reading the search catalog: {e}");
        let c = self.store.get(cluster).await.map_err(fail)?.ok_or_else(|| format!("no live search cluster {cluster}"))?;
        let mut holder = Holder { id: c.id, copy: false, maker: maker.to_string() };
        let mut parent = c.parent_id;
        for _ in 0..MAX_DEPTH {
            let Some(p) = parent.take() else { break };
            holder.id = p.clone();
            holder.copy = true;
            // A deleted parent ends the line there.
            parent = self.store.get(&p).await.map_err(fail)?.and_then(|c| c.parent_id);
        }
        Ok((holder, secrets))
    }
}

/// What a setting's value is, by roll secrets' own parser (`Reference::parse`): exactly
/// `roll://…` is a reference, a near miss (a space around it, another case) is refused.
pub fn classify(value: &str) -> search_es::secret_refs::Setting {
    use search_es::secret_refs::Setting;
    match roll_secrets::Reference::parse(value) {
        Ok(Some(_)) => Setting::Reference,
        Ok(None) => Setting::Value,
        Err(e) => Setting::Malformed(e.to_string()),
    }
}

#[async_trait]
impl SecretRefs for CatalogRefs {
    fn classify(&self, value: &str) -> search_es::secret_refs::Setting {
        classify(value)
    }

    async fn resolve(&self, cluster: &str, maker: &str, reference: &str) -> Result<Revealed, String> {
        let (holder, secrets) = self.holder(cluster, maker).await?;
        secrets.resolve(&holder, reference).await
    }

    async fn digest(&self, cluster: &str, maker: &str, reference: &str) -> Result<String, String> {
        let (holder, secrets) = self.holder(cluster, maker).await?;
        secrets.digest(&holder, reference).await
    }
}
