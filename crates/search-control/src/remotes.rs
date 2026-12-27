//! Remote clusters between a person's own search clusters (cross-cluster search; Elastic
//! Cloud's remote clusters between deployments, Elasticsearch 9's API key based remote cluster
//! security). docs/search/README.md, "Cross-cluster search".
//!
//! - **Who may link**: whoever may administer both clusters, as roll-access decides it: the
//!   operator, a person for their own clusters, a project member whose role there lets them
//!   administer each (docs/members.md). [`Control::link_remote`] links only a target its caller
//!   may (`PUT …/remotes/{alias}` needs admin on both at the gate too); any other answers exactly
//!   as one that doesn't exist, since names are global. The link keeps who made it, and holds
//!   only while they still may administer the target, asked of roll-access on every use
//!   ([`Control::link_holds`]: a removed or demoted member's links stop at once), and only to the
//!   target its credentials' row was made for, so a deleted cluster's name taken by someone else
//!   never inherits it. On the cluster's own endpoint (`PUT _cluster/settings`) a remote may name
//!   only a cluster of the same owner, or one a link that holds points at ([`Control::linked`]).
//! - **Credentials**: the remote issues a `cross_cluster` API key (`search` access patterns);
//!   the local cluster keeps it as `cluster.remote.<alias>.credentials`, a secure setting, here
//!   in the catalog (`search_remotes`), sealed under the catalog's key (the deployment's, or on a
//!   single node without one the node's own) and bound to its row (cluster, alias, target), never
//!   returned. Revoking the key on the remote cuts the link.
//! - **Execution**: a remote's part runs on the remote cluster's owner through [`Control`]'s
//!   own in-process call or signed fleet forward, never over the public endpoint, so IP
//!   allowlists don't apply to it. A sleeping remote wakes for it.

use crate::control::{Control, ControlError, Result};
use crate::store::{RemoteLink, SearchCluster};
use async_trait::async_trait;
use base64::Engine;
use search_es::remote::links::{Links, REMOTE_ACCESS_HEADER};
use search_es::{EsError, EsRequest, EsResponse};
use serde_json::{Value, json};
use std::sync::{OnceLock, Weak};

/// The control plane as search-es's [`Links`].
pub struct ControlLinks {
    control: OnceLock<Weak<Control>>,
    domain: Option<String>,
}

impl ControlLinks {
    pub fn new(domain: Option<String>) -> Self {
        Self { control: OnceLock::new(), domain }
    }

    pub(crate) fn set(&self, c: Weak<Control>) {
        let _ = self.control.set(c);
    }

    fn control(&self) -> Option<std::sync::Arc<Control>> {
        self.control.get().and_then(Weak::upgrade)
    }
}

/// The roll search cluster an address names: `name`, `name:port`, or the cluster's endpoint
/// under the node's domain (`name.<domain>[:port]`, with or without `https://`).
pub fn target(address: &str, domain: Option<&str>) -> Option<String> {
    let a = address.trim();
    let a = a.strip_prefix("https://").or_else(|| a.strip_prefix("http://")).unwrap_or(a);
    let a = a.split('/').next().unwrap_or_default().trim_end_matches('.');
    let host = a.rsplit_once(':').filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).map_or(a, |(h, _)| h);
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let label = if host.contains('.') { search_server::auth::host_label(&host, domain)? } else { host };
    crate::control::valid_name(&label).then_some(label)
}

/// Whether `local` can name `target` as a remote at all: two clusters of one flavor (Elasticsearch
/// and OpenSearch don't link to each other, as outside roll), not the same one. Who may link them
/// is the caller's decision ([`Control::link_remote`]).
pub fn linkable(local: &SearchCluster, target: &SearchCluster) -> bool {
    local.id != target.id && local.flavor == target.flavor && matches!(local.flavor.as_str(), "elasticsearch" | "opensearch")
}

/// Whether a link's credentials are an OpenSearch-flavor link's user (else a `cross_cluster` key).
fn is_os_link(key_id: &str) -> bool {
    key_id.starts_with(search_es::xpack::security::opensearch::REMOTE_LINK_PREFIX)
}

/// An OpenSearch-flavor link's ceiling, the one role of its user on the target, from the link's
/// `access` (`{"search": [{"names": [...]}]}`, every non-hidden index when unset): reading and the
/// shard lookups a scroll's part asks for, on those names only, and the read-only composite
/// requests; no other cluster or security
/// permission.
fn os_ceiling(access: Option<&Value>, local: &str) -> Result<Value> {
    let bad = || ControlError::Invalid("access: an OpenSearch-flavor link takes {\"search\": [{\"names\": [...]}]}: index names or patterns, none hidden".into());
    let mut names = Vec::new();
    match access {
        None => names.push("*".to_string()),
        Some(Value::Object(a)) if a.len() == 1 => {
            for e in a.get("search").and_then(Value::as_array).filter(|s| !s.is_empty()).ok_or_else(bad)? {
                let e = e.as_object().filter(|e| e.len() == 1).ok_or_else(bad)?;
                for n in e.get("names").and_then(Value::as_array).filter(|n| !n.is_empty()).ok_or_else(bad)? {
                    // No templates (`${user.name}`, `${attr.…}`: filled from the identity the
                    // linking cluster sends) and no `/regex/`: names and `*` patterns only.
                    let n = n.as_str().filter(|n| !n.is_empty() && n.len() <= 255 && !n.starts_with(['.', '-', '_']) && !n.contains([':', ',', ' ', '$', '{', '}', '/'])).ok_or_else(bad)?;
                    names.push(n.to_string());
                }
            }
        }
        Some(_) => return Err(bad()),
    }
    Ok(json!({
        "description": format!("roll: remote cluster link from {local}"),
        // The read-only composite requests (`_msearch`, scrolls), whose items are then checked
        // on their indices.
        "cluster_permissions": ["cluster_composite_ops_ro"],
        "index_permissions": [{ "index_patterns": names, "allowed_actions": ["read", "indices:admin/shards/search_shards"] }],
    }))
}

/// Who a link the operator (or an admin) made was made by.
pub const OPERATOR: &str = "operator";

/// Whether a link's maker may still administer its target ([`Control::set_link_makers`]). `Err`:
/// it couldn't be looked up, which is no answer.
pub type LinkMakers = std::sync::Arc<dyn Fn(&str, &str) -> std::result::Result<bool, String> + Send + Sync>;

/// The answer for a target the caller can't link to: the same as for one that doesn't exist.
fn no_target(name: &str) -> ControlError {
    ControlError::NotFound(format!("no search cluster {name}"))
}

/// The most remote clusters one cluster holds credentials for: each search may fan out to all.
pub const MAX_REMOTES: usize = 20;

/// What a remote's credentials are sealed for: their row.
pub(crate) fn kind(cluster_id: &str, alias: &str, target_id: &str) -> String {
    format!("search remote credentials {cluster_id} {alias} {target_id}")
}

/// A remote alias as a setting name takes it: letters, digits, `-` and `_`.
pub fn valid_alias(a: &str) -> bool {
    (1..=64).contains(&a.len()) && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The `(id, secret)` of an encoded API key (`base64(id:secret)`).
fn decode_key(encoded: &str) -> Option<(String, String)> {
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (id, secret) = text.split_once(':')?;
    let id = id.split_once('@').map_or(id, |(i, _)| i);
    (!id.is_empty() && !secret.is_empty()).then(|| (id.to_string(), secret.to_string()))
}

#[async_trait]
impl Links for ControlLinks {
    fn target(&self, address: &str) -> Option<String> {
        target(address, self.domain.as_deref())
    }

    async fn may_link(&self, local: &str, target: &str) -> bool {
        let Some(c) = self.control() else { return false };
        match (c.get(local).await, c.get(target).await) {
            (Ok(l), Ok(t)) => c.linked(&l, &t).await,
            _ => false,
        }
    }

    async fn has_credentials(&self, local: &str, alias: &str) -> bool {
        let Some(c) = self.control() else { return false };
        match c.get(local).await {
            Ok(l) => c.store.remote(&l.id, alias).await.ok().flatten().is_some(),
            Err(_) => false,
        }
    }

    async fn send(&self, local: &str, alias: &str, target: &str, req: EsRequest) -> std::result::Result<EsResponse, EsError> {
        // Elasticsearch's answer for a remote it can't reach; why, when it's the setup's.
        let unreachable = |why: Option<&str>| EsError::new(500, "connect_transport_exception", format!("Unable to connect to [{alias}]{}", why.map(|w| format!(": {w}")).unwrap_or_default()));
        let Some(c) = self.control() else { return Err(unreachable(None)) };
        let (Ok(l), Ok(t)) = (c.get(local).await, c.get(target).await) else { return Err(unreachable(None)) };
        let Ok(Some(row)) = c.store.remote(&l.id, alias).await else {
            return Err(unreachable(Some("the remote has no credentials (cluster.remote.<alias>.credentials): link it through roll's API")));
        };
        // Made for this target (a name may have been deleted and taken since), by someone who
        // may still administer it.
        if c.link_holds(&row, &l, &t).await != Ok(true) {
            return Err(unreachable(None));
        }
        let Some(encoded) = c.open_remote_credentials(&row) else { return Err(unreachable(Some("its credentials can't be opened on this node"))) };
        let Some((key_id, secret)) = decode_key(&encoded) else { return Err(unreachable(Some("its credentials aren't an API key"))) };
        // Made for the target's flavor: a cluster that switched since has the other kind.
        if is_os_link(&key_id) != (t.flavor == "opensearch") {
            return Err(unreachable(Some("its credentials were made for the cluster's other flavor: link it again through roll's API")));
        }
        Ok(c.send_link(&t, &key_id, &secret, req).await)
    }

    async fn follow_check(&self, local: &str, alias: &str, leader: &str, index_uuid: &str) -> search_es::remote::links::FollowCheck {
        match self.control() {
            Some(c) => c.follow_check(local, alias, leader, index_uuid).await,
            None => search_es::remote::links::FollowCheck::Unknown("the control plane is gone".into()),
        }
    }
}

/// A linked remote's request without the headers only roll says: credentials (the key goes on
/// after), the host, a repository's maker (only `Control::put_repository`), and roll's revocation
/// of a key from before a switch of flavor.
fn link_headers(req: &mut EsRequest) {
    req.headers.retain(|(k, _)| {
        !k.eq_ignore_ascii_case("authorization")
            && !k.eq_ignore_ascii_case("host")
            && !k.eq_ignore_ascii_case(search_es::secret_refs::MAKER_HEADER)
            && !k.eq_ignore_ascii_case(search_es::xpack::entsearch::sync::stream::LINK_HEADER)
            && !k.eq_ignore_ascii_case(search_es::xpack::entsearch::sync::roll_postgres::LINK_HEADER)
            && !k.eq_ignore_ascii_case(search_es::xpack::security::DORMANT_KEY_HEADER)
    });
}

impl Control {
    /// Whether the cluster's own endpoint may name `target` as a remote of `local`
    /// (`PUT _cluster/settings`): a cluster of the same owner, or one roll linked it to through
    /// the API ([`Control::link_remote`], whose caller could administer both). A stranger's
    /// cluster answers as one that doesn't exist.
    pub async fn linked(&self, local: &SearchCluster, target: &SearchCluster) -> bool {
        if !linkable(local, target) {
            return false;
        }
        if local.owner.is_some() && local.owner == target.owner {
            return true;
        }
        for r in self.store.remotes(&local.id).await.unwrap_or_default() {
            if self.link_holds(&r, local, target).await == Ok(true) {
                return true;
            }
        }
        false
    }

    /// Lets roll-access say whether a link's maker may still administer its target:
    /// `f(maker, target id)`, blocking. Without it (dev nodes, tests) a person's link holds only to
    /// a target they own. Once.
    pub fn set_link_makers(&self, f: LinkMakers) {
        let _ = self.link_makers.set(f);
    }

    /// Whether link `row` of `local` still reaches `target`: made for that very cluster, both
    /// linkable, and by someone who may still administer it (the operator; a person as roll-access
    /// decides now; a link made before makers were kept, only between clusters of one owner).
    /// `Err`: that couldn't be looked up. Nothing crosses the link then, and nothing ends for good.
    pub async fn link_holds(&self, row: &RemoteLink, local: &SearchCluster, target: &SearchCluster) -> std::result::Result<bool, String> {
        if row.target_id != target.id || row.cluster_id != local.id || !linkable(local, target) {
            return Ok(false);
        }
        Ok(match row.made_by.as_deref() {
            None => local.owner == target.owner,
            Some(OPERATOR) => true,
            Some(maker) => match self.link_makers.get() {
                Some(f) => {
                    let (f, maker, id) = (f.clone(), maker.to_string(), target.id.clone());
                    tokio::task::spawn_blocking(move || f(&maker, &id)).await.map_err(|e| e.to_string())??
                }
                None => target.owner.as_deref() == Some(maker),
            },
        })
    }

    /// Opens a remote's sealed credentials (`None`: sealed under another key, or tampered with).
    fn open_remote_credentials(&self, row: &RemoteLink) -> Option<String> {
        self.store.open_secret(&kind(&row.cluster_id, &row.alias, &row.target_id), &row.credentials)
    }

    /// Sends a linked remote's request to cluster `t` as cross-cluster key `key_id`, on `t`'s
    /// owner (here, or forwarded signed): roll's own call, which the target's IP allowlist
    /// doesn't filter and which wakes it.
    async fn send_link(&self, t: &SearchCluster, key_id: &str, secret: &str, mut req: EsRequest) -> EsResponse {
        link_headers(&mut req);
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{key_id}@{}:{secret}", t.name));
        // An OpenSearch-flavor link's user signs in with Basic auth, a cross-cluster key as itself.
        let scheme = if is_os_link(key_id) { "Basic" } else { "ApiKey" };
        req.headers.push(("Authorization".into(), format!("{scheme} {token}")));
        self.on_owner(&t.name, req).await
    }

    /// The remotes cluster `id` holds credentials for, with their targets' names.
    pub async fn remotes(&self, id: &str) -> Result<Vec<Value>> {
        let c = self.get(id).await?;
        let mut out = Vec::new();
        for r in self.store.remotes(&c.id).await? {
            let target = self.get(&r.target_id).await.ok();
            let connected = match &target {
                Some(t) => self.link_holds(&r, &c, t).await == Ok(true),
                None => false,
            };
            out.push(json!({
                "alias": r.alias,
                "cluster": target.as_ref().map(|t| t.name.clone()),
                "cluster_id": r.target_id,
                "key_id": r.key_id,
                "minted": r.minted,
                "created_at": r.created_at,
                "connected": connected,
            }));
        }
        Ok(out)
    }

    /// Links cluster `id` to cluster `target` as its remote `alias` (`PUT …/remotes/{alias}`):
    /// stores the credentials sealed and sets `cluster.remote.<alias>.*` (proxy mode, the
    /// target's name). `api_key`: a `cross_cluster` key the person made on the target
    /// (`POST _security/cross_cluster/api_key`), checked there; else roll makes one with
    /// `access` (Elasticsearch's shape; default: search every index). `may_admin`: whether the
    /// caller may administer the target, as roll-access decides it (any other answers as missing).
    /// `made_by`: [`OPERATOR`] or the person linking it, whose rights it holds by from now on.
    #[allow(clippy::too_many_arguments)]
    pub async fn link_remote(
        &self,
        id: &str,
        alias: &str,
        target: &str,
        skip_unavailable: Option<bool>,
        access: Option<Value>,
        api_key: Option<&str>,
        may_admin: impl Fn(&SearchCluster) -> bool,
        made_by: &str,
    ) -> Result<Value> {
        if !valid_alias(alias) {
            return Err(ControlError::Invalid("alias: 1 to 64 letters, digits, - and _".into()));
        }
        let c = self.get(id).await?;
        let held = self.store.remotes(&c.id).await?;
        if held.len() >= MAX_REMOTES && !held.iter().any(|r| r.alias == alias) {
            return Err(ControlError::Conflict(format!("cluster {} has {MAX_REMOTES} remote clusters already, the most one may have: unlink one first", c.name)));
        }
        let t = match self.get(target).await {
            Ok(t) if t.id == c.id => return Err(ControlError::Invalid("a cluster can't be its own remote".into())),
            Ok(t) if may_admin(&t) && linkable(&c, &t) => t,
            _ => return Err(no_target(target)),
        };
        let os = t.flavor == "opensearch";
        let (key_id, encoded, minted) = match api_key {
            Some(_) if os => return Err(ControlError::Invalid("api_key: OpenSearch-flavor clusters have no cross-cluster API keys; leave it out and roll makes the link's user on the target".into())),
            None if os => {
                let made_on = t.id.clone();
                let (name, password) = self
                    .os_user(&t, search_es::xpack::security::opensearch::REMOTE_LINK_PREFIX, Some(os_ceiling(access.as_ref(), &c.name)?), &format!("roll: remote cluster link from {} as {alias}", c.name), None, &[(search_es::xpack::security::opensearch::REMOTE_LINK_ATTRIBUTE, made_on.as_str())])
                    .await?;
                (name.clone(), base64::engine::general_purpose::STANDARD.encode(format!("{name}:{password}")), true)
            }
            Some(k) => {
                let Some((key_id, secret)) = decode_key(k) else { return Err(ControlError::Invalid("api_key: the encoded cross-cluster API key (base64 of id:secret)".into())) };
                // It must authenticate on the target as one of its cross-cluster keys.
                let mut probe = EsRequest::new("GET", "/_security/_authenticate");
                probe.headers.push((REMOTE_ACCESS_HEADER.into(), json!({ "cluster": c.name, "roles": [] }).to_string()));
                let r = self.send_link(&t, &key_id, &secret, probe).await;
                let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
                if r.status != 200 || v["api_key"]["id"].as_str() != Some(key_id.as_str()) {
                    return Err(ControlError::Invalid(format!("api_key isn't a valid cross-cluster API key of cluster {}", t.name)));
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{key_id}:{secret}"));
                (key_id, encoded, false)
            }
            None => {
                let access = access.unwrap_or_else(|| json!({ "search": [{ "names": ["*"] }] }));
                let body = json!({ "name": format!("roll remote {} as {alias}", c.name), "access": access, "metadata": { "roll_remote": { "cluster": c.id, "alias": alias } } });
                let r = self.call_unbilled(&t, EsRequest::json("POST", "/_security/cross_cluster/api_key", serde_json::to_vec(&body).unwrap_or_default())).await;
                let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
                match (r.status, v["id"].as_str(), v["encoded"].as_str()) {
                    (200, Some(i), Some(e)) => (i.to_string(), e.to_string(), true),
                    (400, _, _) => return Err(ControlError::Invalid(format!("access: {}", v["error"]["reason"].as_str().unwrap_or("invalid")))),
                    (s, _, _) => return Err(ControlError::Internal(anyhow::anyhow!("making a cross-cluster API key of cluster {} failed ({s})", t.name))),
                }
            }
        };
        let k = kind(&c.id, alias, &t.id);
        // Sealed under the catalog's key: the deployment's, or on a single node without one
        // (`ROLL_SECRET_KEY` unset) the node's own, sealed again with the deployment's once it has
        // one (`Store::seal_remote_credentials`, as the node starts).
        let credentials = self.store.seal_secret(&k, &encoded);
        let row = RemoteLink { cluster_id: c.id.clone(), alias: alias.to_string(), target_id: t.id.clone(), key_id: key_id.clone(), credentials, minted, created_at: crate::control::now(), made_by: Some(made_by.to_string()) };
        let replaced = self.store.put_remote(&row).await?;
        let mut settings = serde_json::Map::new();
        let prefix = format!("cluster.remote.{alias}");
        // OpenSearch takes a transport address (`host:port`; its default port).
        let address = if os { format!("{}:9300", t.name) } else { t.name.clone() };
        settings.insert(format!("{prefix}.mode"), json!("proxy"));
        settings.insert(format!("{prefix}.proxy_address"), json!(address));
        settings.insert(format!("{prefix}.seeds"), Value::Null);
        if let Some(s) = skip_unavailable {
            settings.insert(format!("{prefix}.skip_unavailable"), json!(s.to_string()));
        }
        let r = self.call_unbilled(&c, EsRequest::json("PUT", "/_cluster/settings", serde_json::to_vec(&json!({ "persistent": settings })).unwrap_or_default())).await;
        if r.status != 200 {
            // Leave nothing behind: the old credentials back, the new key gone.
            match &replaced {
                Some(old) => drop(self.store.put_remote(old).await),
                None => drop(self.store.delete_remote(&c.id, alias).await),
            }
            if minted {
                let _ = self.revoke_remote_key(&t.id, &key_id).await;
            }
            let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            return Err(ControlError::Internal(anyhow::anyhow!("setting remote {alias} of cluster {} failed ({}): {}", c.name, r.status, v["error"]["reason"])));
        }
        // The credentials it replaced go now; a failure is the caller's to know (the new link
        // works, the old user or key is still on the target), never swallowed.
        if let Some(old) = replaced.filter(|o| o.minted && o.key_id != key_id)
            && let Err(e) = self.revoke_remote_key(&old.target_id, &old.key_id).await
        {
            return Err(ControlError::Internal(anyhow::anyhow!("remote {alias} of cluster {} is linked with new credentials, but its old ones ({}) couldn't be revoked on the target: {e}", c.name, old.key_id)));
        }
        let mut out = json!({ "alias": alias, "cluster": t.name, "cluster_id": t.id, "mode": "proxy", "proxy_address": address, "key_id": key_id, "minted": minted });
        if let Some(s) = skip_unavailable {
            out["skip_unavailable"] = json!(s);
        }
        Ok(out)
    }

    /// Unlinks remote `alias` of cluster `id`: its `cluster.remote.<alias>.*` settings and
    /// credentials go, and a key roll made is revoked on the target.
    pub async fn unlink_remote(&self, id: &str, alias: &str) -> Result<()> {
        let c = self.get(id).await?;
        let Some(row) = self.store.remote(&c.id, alias).await? else { return Err(ControlError::NotFound(format!("cluster {} has no remote {alias}", c.name))) };
        // The target's key or user first: a failure leaves the link as it was, for a retry
        // (gone already counts as revoked).
        if row.minted {
            self.revoke_remote_key(&row.target_id, &row.key_id).await?;
        }
        let mut settings = serde_json::Map::new();
        for k in ["mode", "proxy_address", "seeds", "skip_unavailable", "server_name", "proxy_socket_connections", "node_connections", "transport.ping_schedule", "transport.compress"] {
            settings.insert(format!("cluster.remote.{alias}.{k}"), Value::Null);
        }
        let r = self.call_unbilled(&c, EsRequest::json("PUT", "/_cluster/settings", serde_json::to_vec(&json!({ "persistent": settings, "transient": settings })).unwrap_or_default())).await;
        if r.status != 200 {
            return Err(ControlError::Internal(anyhow::anyhow!("removing remote {alias} of cluster {} failed ({})", c.name, r.status)));
        }
        self.store.delete_remote(&c.id, alias).await?;
        Ok(())
    }

    /// Revokes the cross-cluster keys roll made for cluster `id`'s remotes, on their targets
    /// (before its rows go, at a hard delete or a purge).
    pub(crate) async fn revoke_remote_keys_of(&self, id: &str) -> Result<()> {
        for r in self.store.remotes(id).await?.into_iter().filter(|r| r.minted) {
            self.revoke_remote_key(&r.target_id, &r.key_id).await?;
        }
        Ok(())
    }

    /// Revokes cross-cluster key `key_id` on cluster `target_id`, or an OpenSearch-flavor link's
    /// user (gone already counts). On a deleted target the revoke is kept for its restore
    /// (`keep_revoke`, as `revoke_link` keeps one), which would bring the key or user back.
    async fn revoke_remote_key(&self, target_id: &str, key_id: &str) -> Result<()> {
        let t = match self.get(target_id).await {
            Ok(t) => t,
            Err(ControlError::NotFound(_)) => {
                let kept = if is_os_link(key_id) { format!("osuser:{key_id}") } else { format!("key:{key_id}") };
                return self.keep_revoke(target_id, &kept).await.map(drop);
            }
            Err(e) => return Err(e),
        };
        if is_os_link(key_id) {
            // An OpenSearch-flavor link's user and its one role.
            let api = "/_plugins/_security/api";
            // The user, then its one role (gone already counts, so a retry finishes the job).
            let gone = |status: u16| status < 300 || status == 404;
            let r = self.call_unbilled(&t, EsRequest::new("DELETE", &format!("{api}/internalusers/{}", urlencoding::encode(key_id)))).await;
            if !gone(r.status) {
                return Err(ControlError::Internal(anyhow::anyhow!("removing remote link user {key_id} of cluster {} failed ({})", t.name, r.status)));
            }
            let r = self.call_unbilled(&t, EsRequest::new("DELETE", &format!("{api}/roles/{}", urlencoding::encode(key_id)))).await;
            return if gone(r.status) { Ok(()) } else { Err(ControlError::Internal(anyhow::anyhow!("removing remote link role {key_id} of cluster {} failed ({})", t.name, r.status))) };
        }
        let body = serde_json::to_vec(&json!({ "ids": [key_id] })).unwrap_or_default();
        let r = self.call_unbilled(&t, EsRequest::json("DELETE", "/_security/api_key", body)).await;
        if r.status < 300 || r.status == 404 { Ok(()) } else { Err(ControlError::Internal(anyhow::anyhow!("revoking remote key {key_id} of cluster {} failed ({})", t.name, r.status))) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A linked remote's request carries none of the headers only roll says, whoever sent them.
    #[test]
    fn link_requests_drop_rolls_own_headers() {
        let mut req = EsRequest::new("DELETE", "/_security/api_key");
        for k in ["Authorization", "Host", search_es::secret_refs::MAKER_HEADER, "X-Roll-Dormant-Key", "Content-Type"] {
            req.headers.push((k.to_string(), "x".into()));
        }
        link_headers(&mut req);
        let kept: Vec<&str> = req.headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kept, ["Content-Type"]);
    }

    #[test]
    fn targets() {
        let d = Some("search.example.com");
        assert_eq!(target("logs", d), Some("logs".into()));
        assert_eq!(target("logs:9300", d), Some("logs".into()));
        assert_eq!(target("https://logs.search.example.com:443/", d), Some("logs".into()));
        assert_eq!(target("logs.search.example.com", d), Some("logs".into()));
        assert_eq!(target("logs.elsewhere.com:9300", d), None);
        assert_eq!(target("127.0.0.1:9300", d), None);
        assert_eq!(target("[::1]:9300", d), None);
        assert_eq!(target("Logs", None), Some("logs".into()));
        assert_eq!(target("bad_name", None), None);
    }
}
