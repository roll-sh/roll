//! Secrets a cluster keeps in its stored state, sealed at rest: a watch's HTTP passwords,
//! credential headers and URLs, connector and Fleet secrets, inference endpoints' keys.
//!
//! Elasticsearch stores them as given unless `xpack.watcher.encrypt_sensitive_data` and a
//! system key are set; roll seals them whenever the node has a key (rolld's `ROLL_SECRET_KEY`,
//! through [`Sealer::from_secret`]): AES-256-GCM under a key derived from it, a fresh nonce per
//! value and the value's kind as associated data, so a sealed password can't be moved into
//! another kind's slot. A sealed value is a string, `::roll_sealed::v1:` and the base64 of the
//! nonce and ciphertext, so it travels through cluster state, snapshots and branches unchanged.
//!
//! Every kind is bound to the cluster ([`bind`]: its id in roll's catalog), so a value doesn't
//! open in another cluster's state: a branch starts from a copy of its parent's, and the
//! parent's secrets (its provider keys, its connectors' API keys, its webhooks' tokens) are the
//! parent's, which the branch's people may not be allowed to read. A branch's copy holds
//! [`INHERITED`] in their place ([`crate::branch::mark_inherited`]): using one is an error that
//! says to give the secret again on the branch.
//!
//! A node without a key refuses to store a secret a client gives (a 400 naming
//! `ROLL_SECRET_KEY`) rather than keep it in the clear, unless it opts in for local development
//! ([`crate::ClusterConfig::unsealed_secrets`]: the dev server, tests), when values are stored as
//! given, as on Elasticsearch. A node that gains a key seals what was kept in the clear as each
//! cluster opens ([`seal_leftovers`]), and persists it at once.
//! Values are opened only where they are used (a request sent, a secret read back through its
//! own API); everything that prints them redacts them as before.

use roll_crypto::aead::Aes256Gcm;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::sync::Arc;

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};

const PREFIX: &str = "::roll_sealed::v1:";

/// What a branch's copy holds in place of a secret of its parent's ([`crate::branch`]): it never
/// opens, and using it is an error that says to give the secret again on the branch.
pub const INHERITED: &str = "::roll_inherited::";

/// `kind` bound to this cluster (`<kind>:<cluster id>`, [`crate::branch::cluster_id`]): a value
/// sealed for it opens only in this cluster's state, never in a branch's copy of it.
pub fn bind(cluster: &Cluster, kind: &str) -> String {
    format!("{kind}:{}", crate::branch::cluster_id(cluster))
}

/// The error of using a secret a branch didn't get from its parent ([`INHERITED`]).
pub fn inherited(what: &str) -> EsError {
    EsError::illegal_argument(format!("this branch doesn't have the parent's {what}; set it on the branch"))
}

/// What `kind` names (bound or not), for messages: its part before the cluster.
fn label(kind: &str) -> &str {
    kind.split(':').next().unwrap_or(kind)
}

/// Seals and opens a cluster's stored secrets, and makes the web crawler's site verification
/// tokens ([`Sealer::site_token`]) under a key of their own.
pub struct Sealer {
    /// The current deployment key's seals; the previous and next ones' open too, while a rotation
    /// runs (docs/secrets.md, "Key rotation").
    ciphers: roll_keyring::Ring<Key>,
    site_key: [u8; 32],
}

/// One key's cipher and its id ([`Sealer::key_id`]).
struct Key {
    cipher: Aes256Gcm,
    id: String,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer(..)")
    }
}

impl Sealer {
    /// The sealer of a deployment secret (at least 32 bytes of it).
    pub fn from_secret(secret: &str) -> Option<Arc<Sealer>> {
        let (key, site_key) = Sealer::derive(secret)?;
        Some(Arc::new(Sealer { ciphers: roll_keyring::Ring::of(key), site_key }))
    }

    /// The deployment key's sealer: its current key seals and makes site tokens, every one opens.
    pub fn from_keys(keys: &roll_keyring::DeploymentKeys) -> Option<Arc<Sealer>> {
        let site_key = Sealer::derive(keys.current())?.1;
        let ciphers = keys.ring(|k| Sealer::derive(k).map(|(c, _)| c).ok_or(())).ok()?;
        Some(Arc::new(Sealer { ciphers, site_key }))
    }

    fn derive(secret: &str) -> Option<(Key, [u8; 32])> {
        if secret.trim().len() < 32 {
            return None;
        }
        let (mut key, mut site_key, mut id) = (zeroize::Zeroizing::new([0u8; 32]), [0u8; 32], [0u8; 6]);
        roll_crypto::kdf::hkdf_sha256(None, secret.as_bytes(), b"roll search: sealed cluster secrets v1", key.as_mut());
        roll_crypto::kdf::hkdf_sha256(None, secret.as_bytes(), b"roll search: crawler site verification tokens v1", &mut site_key);
        roll_crypto::kdf::hkdf_sha256(None, secret.as_bytes(), b"roll search: key id v1", &mut id);
        let id = id.iter().map(|b| format!("{b:02x}")).collect();
        Some((Key { cipher: Aes256Gcm::new(&key), id }, site_key))
    }

    /// The sealing key's id: derived from the key under a label of its own, never the key.
    pub fn key_id(&self) -> String {
        self.ciphers.sealing().id.clone()
    }

    /// The ids of every key that opens here, the sealing one first.
    pub fn opening_ids(&self) -> Vec<String> {
        self.ciphers.iter().map(|k| k.id.clone()).collect()
    }

    /// Whether this node moves what a rotation's previous key sealed onto its own
    /// ([`roll_keyring::Ring::rotating`]).
    pub fn rotating(&self) -> bool {
        self.ciphers.rotating()
    }

    /// What `stored`, sealed for `kind`, becomes under the sealing key: [`roll_keyring::Reseal::Current`]
    /// for anything that isn't a sealed value (in the clear, [`INHERITED`]).
    pub fn reseal_text(&self, kind: &str, stored: &str) -> roll_keyring::Reseal {
        let Some(raw) = stored.strip_prefix(PREFIX).and_then(|b| STANDARD.decode(b).ok()) else {
            return match is_sealed(stored) {
                true => roll_keyring::Reseal::Unopened,
                false => roll_keyring::Reseal::Current,
            };
        };
        self.ciphers.reseal(|k| k.cipher.open(kind.as_bytes(), &raw), |k, plain| format!("{PREFIX}{}", STANDARD.encode(k.cipher.seal(kind.as_bytes(), &plain))))
    }

    /// The token `identity` publishes to verify `site` for the web crawler: HMAC-SHA256 of the
    /// identity's length (8 bytes, big-endian), the identity and the site, under a key derived
    /// from the secret for this alone (its own label, apart from sealing's),
    /// base64url, its first 22 characters (132 bits). The same owner and site give the same token
    /// for as long as the secret stays, so a published record outlives every row that named it; a
    /// new secret gives new tokens.
    pub fn site_token(&self, identity: &str, site: &str) -> String {
        use roll_crypto::hmac::Mac;
        let mut mac = <roll_crypto::hmac::Hmac<roll_crypto::sha2::Sha256> as roll_crypto::hmac::Mac>::new_from_slice(&self.site_key).expect("HMAC takes any key length");
        // Length-prefixed, so no identity and site run into another pair's.
        mac.update(&(identity.len() as u64).to_be_bytes());
        mac.update(identity.as_bytes());
        mac.update(site.as_bytes());
        let mut t = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        t.truncate(22);
        t
    }

    fn seal(&self, kind: &str, plain: &str) -> String {
        let out = self.ciphers.sealing().cipher.seal(kind.as_bytes(), plain.as_bytes());
        format!("{PREFIX}{}", STANDARD.encode(out))
    }

    /// `plain` sealed for `kind` (a secret kept outside a cluster's state: roll's control
    /// plane binds it to its row through `kind`).
    pub fn seal_text(&self, kind: &str, plain: &str) -> String {
        self.seal(kind, plain)
    }

    /// What [`Sealer::seal_text`] sealed for `kind`; `None` for anything else.
    pub fn open_text(&self, kind: &str, stored: &str) -> Option<String> {
        self.open(kind, stored.strip_prefix(PREFIX)?)
    }

    fn open(&self, kind: &str, sealed: &str) -> Option<String> {
        let raw = STANDARD.decode(sealed).ok()?;
        let plain = self.ciphers.open(|k| k.cipher.open(kind.as_bytes(), &raw))?;
        String::from_utf8(plain.to_vec()).ok()
    }
}

/// The refusal of a node without a key to store a `kind` in the clear.
pub fn keyless(kind: &str) -> EsError {
    EsError::illegal_argument(format!(
        "this node has no sealing key (ROLL_SECRET_KEY), so a {} would be stored in the clear: it isn't stored. Have the operator set ROLL_SECRET_KEY",
        label(kind)
    ))
}

/// Whether the cluster may keep a secret: sealed under a key, or in the clear on a node that
/// opted in ([`crate::ClusterConfig::unsealed_secrets`]).
pub fn may_store(cluster: &Cluster) -> bool {
    cluster.config.sealer.is_some() || cluster.config.unsealed_secrets
}

/// A secret a client just gave, as the cluster stores it: sealed when the node has a key, even
/// when it looks sealed already. Unlike [`seal`], nothing given is kept as a sealed value: a
/// client must not plant one (copied from a snapshot, or another cluster on the node) for the
/// node to open and send where the client chooses. Refused on a node without a key ([`keyless`]).
pub fn seal_given(cluster: &Cluster, kind: &str, plain: &str) -> EsResult<String> {
    seal_given_with(cluster.config.sealer.as_deref(), cluster.config.unsealed_secrets, kind, plain)
}

/// [`seal_given`] with the node's sealer and its opt-in in hand (inside a state update): the one
/// place a secret a client gives is sealed, kept as given on a node that opted in
/// ([`crate::ClusterConfig::unsealed_secrets`]), or refused ([`keyless`]).
pub fn seal_given_with(sealer: Option<&Sealer>, unsealed: bool, kind: &str, plain: &str) -> EsResult<String> {
    // Kept as it is: it never opens ([`open`]), so it can't carry anything.
    if plain == INHERITED {
        return Ok(INHERITED.to_string());
    }
    match sealer {
        Some(s) => Ok(s.seal(kind, plain)),
        None if unsealed => Ok(plain.to_string()),
        None => Err(keyless(kind)),
    }
}

/// Whether `v` is a sealed value.
pub fn is_sealed(v: &str) -> bool {
    v.starts_with(PREFIX)
}

/// `plain` as the cluster stores it: sealed when the node has a key (a value sealed already is
/// kept as it is); in the clear refused on a node without a key ([`keyless`]).
pub fn seal(cluster: &Cluster, kind: &str, plain: &str) -> EsResult<String> {
    match &cluster.config.sealer {
        Some(s) if !is_sealed(plain) => Ok(s.seal(kind, plain)),
        None if !is_sealed(plain) && !cluster.config.unsealed_secrets => Err(keyless(kind)),
        _ => Ok(plain.to_string()),
    }
}

/// A stored value in the clear (`stored` as it is when it isn't sealed). A sealed value this
/// node can't open (no key, another deployment's key, another cluster's, tampered with) is an
/// error that names neither the value nor the key; [`INHERITED`] is [`inherited`].
pub fn open(cluster: &Cluster, kind: &str, stored: &str) -> EsResult<String> {
    if stored == INHERITED {
        return Err(inherited(label(kind)));
    }
    let Some(body) = stored.strip_prefix(PREFIX) else { return Ok(stored.to_string()) };
    // Bound values first; the bare kind only for this load after binding them failed.
    let unbound = || cluster.unbound_secrets.load(std::sync::atomic::Ordering::Relaxed) && label(kind) != kind;
    let plain = cluster.config.sealer.as_ref().and_then(|s| s.open(kind, body).or_else(|| unbound().then(|| s.open(label(kind), body)).flatten())).ok_or_else(|| {
        EsError::new(500, "illegal_state_exception", format!("a sealed {} can't be opened here (sealed for another cluster, or under another key)", label(kind)))
    })?;
    if plain == INHERITED {
        return Err(inherited(label(kind)));
    }
    Ok(plain)
}

/// A secret store's entry for `value` (connector and Fleet secrets, `kind` bound to the cluster
/// and the entry): `{"sealed": …}` holding its JSON sealed when the node has a key, `{"value": …}`
/// as given on a node that opted in, refused otherwise ([`keyless`]).
pub fn seal_value(cluster: &Cluster, kind: &str, value: crate::json::Value) -> EsResult<crate::json::Value> {
    match &cluster.config.sealer {
        Some(s) => Ok(crate::obj! { "sealed" => s.seal(kind, &value.to_json()) }),
        None if cluster.config.unsealed_secrets => Ok(crate::obj! { "value" => value }),
        None => Err(keyless(kind)),
    }
}

/// Where a branch's state was copied from: what the host can read of it, so a branch made
/// before secrets were bound to their cluster keeps the secrets it made itself
/// ([`seal_leftovers`]). Sealing draws a fresh nonce, so a sealed value equal byte for byte to one
/// in these states was copied, never made again.
#[async_trait::async_trait]
pub trait Lineage: Send + Sync + std::fmt::Debug {
    /// Saved states (as [`crate::MetaStore`] saves them) the branch's state may have been copied
    /// from: the parent's current one and the parent's oldest kept one (the nearest to when the
    /// branch was made; the branch's own history isn't read, since once pruned it can hold
    /// secrets the branch made). Empty when either can't be read: then nothing counts as the
    /// branch's own. A value the parent had when the branch was made but replaced before its
    /// oldest kept state isn't in either, so it's kept as the branch's own (architecture.md).
    async fn sources(&self) -> Vec<bytes::Bytes>;
}

/// What [`seal_leftovers`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Leftovers {
    /// Records it changed.
    pub changed: usize,
    /// `<family>/<id>` of every record whose secrets it took out as the parent's (on a branch).
    pub taken: Vec<String>,
}

/// A stored secret as the cluster keeps it from now on, sealed under `to` (`kind` bound to the
/// cluster, [`bind`]): a value in the clear (kept by a node without a key) is sealed, and one
/// sealed under the bare `kind` (before secrets were bound to their cluster) is opened and sealed
/// again. Unless it's `inherited` (in a branch's copy of its parent's state) and `copied` says
/// it came from the parent: then it becomes [`INHERITED`]. A value under another key is left as
/// it is (the node may get that key back).
pub fn settle(sealer: &Sealer, inherited: bool, copied: &dyn Fn(&str) -> bool, kind: &str, to: &str, stored: &str) -> String {
    if stored == INHERITED || sealer.open_text(to, stored).is_some() {
        return stored.to_string();
    }
    if inherited && copied(stored) {
        return INHERITED.to_string();
    }
    if !is_sealed(stored) {
        return sealer.seal_text(to, stored);
    }
    match sealer.open_text(kind, stored) {
        Some(plain) => sealer.seal_text(to, &plain),
        None => stored.to_string(),
    }
}

/// Every string, and every record's JSON, of the families [`seal_leftovers`] settles in saved
/// state `raw`: what a copied value equals.
fn secret_values(raw: &[u8], out: &mut std::collections::HashSet<String>) {
    use crate::json::Value;
    use crate::xpack::{entsearch::connectors, fleet, inference, watcher};
    fn strings(v: &Value, out: &mut std::collections::HashSet<String>) {
        match v {
            Value::Str(s) => {
                out.insert(s.clone());
            }
            Value::Obj(m) => m.values().for_each(|x| strings(x, out)),
            Value::Arr(a) => a.iter().for_each(|x| strings(x, out)),
            _ => {}
        }
    }
    let Ok(Some(v)) = crate::json::parse(raw) else { return };
    let xpack = crate::xpack::store::XpackState::from_stored(v.get("xpack").or_else(|| v.get("metadata").and_then(|m| m.get("xpack"))));
    for family in [inference::SECRETS, crate::opensearch::ml::SECRETS, connectors::SECRETS, fleet::SECRETS, watcher::WATCHES, crate::notify::secure::FAMILY] {
        for (_, rec) in xpack.iter(family) {
            out.insert(rec.to_json());
            strings(rec, out);
        }
    }
}

/// (family, id, as read, what it becomes: `None` removes it, whether that takes the parent's out)
type Change = (&'static str, String, crate::json::Value, Option<crate::json::Value>, bool);

/// The changes [`seal_leftovers`] makes to `st`, with `copied` telling a branch's copied values.
fn plan(cluster: &Cluster, st: &crate::meta::ClusterState, sealer: &Sealer, branch: bool, copied: &dyn Fn(&str) -> bool) -> Vec<Change> {
    use crate::json::Value;
    use crate::xpack::{entsearch::connectors, fleet, inference, watcher};
    let mut changes: Vec<Change> = Vec::new();
    let to = bind(cluster, inference::SECRET_KIND);
    for family in inference::SECRET_FAMILIES {
        for (id, rec) in st.metadata.xpack.iter(family) {
            let Value::Obj(m) = rec else { continue };
            let settled: crate::json::Map = m
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.clone(), |s| Value::from(settle(sealer, branch, copied, inference::SECRET_KIND, &to, s)))))
                .collect();
            if &settled != m {
                let taken = settled.values().zip(m.values()).any(|(a, b)| a.as_str() == Some(INHERITED) && b.as_str() != Some(INHERITED));
                changes.push((family, id.clone(), rec.clone(), Some(Value::Obj(settled)), taken));
            }
        }
    }
    for (family, kind) in [(connectors::SECRETS, connectors::SECRET_KIND), (fleet::SECRETS, fleet::SECRET_KIND)] {
        for (id, rec) in st.metadata.xpack.iter(family) {
            let to = format!("{}:{id}", bind(cluster, kind));
            let next = match (rec.get("sealed").and_then(Value::as_str), rec.get("value")) {
                (Some(s), _) if sealer.open_text(&to, s).is_some() => continue,
                _ if branch && copied(&rec.to_json()) => None,
                (Some(s), _) => match sealer.open_text(kind, s) {
                    Some(plain) => Some(crate::obj! { "sealed" => sealer.seal_text(&to, &plain) }),
                    None => continue,
                },
                (None, Some(v)) => Some(crate::obj! { "sealed" => sealer.seal_text(&to, &v.to_json()) }),
                (None, None) => continue,
            };
            let taken = next.is_none();
            changes.push((family, id.clone(), rec.clone(), next, taken));
        }
    }
    // Notification channels' URLs and headers (`_plugins/_notifications`).
    {
        use crate::opensearch::notifications as n;
        let to = bind(cluster, n::SEAL_KIND);
        for (id, rec) in st.metadata.xpack.iter(n::CONFIGS) {
            let Some(Value::Obj(config)) = rec.get("config") else { continue };
            let mut settled = config.clone();
            let _ = n::each_secret(&mut settled, &mut |s| {
                *s = settle(sealer, branch, copied, n::SEAL_KIND, &to, s);
                Ok(())
            });
            if &settled != config {
                let taken = Value::Obj(settled.clone()).to_json().matches(INHERITED).count() > Value::Obj(config.clone()).to_json().matches(INHERITED).count();
                let mut r = rec.clone();
                if let Value::Obj(m) = &mut r {
                    m.insert("config".into(), Value::Obj(settled));
                }
                changes.push((n::CONFIGS, id.clone(), rec.clone(), Some(r), taken));
            }
        }
    }
    // Notification accounts' secure settings, each bound to its own name.
    {
        use crate::notify::secure;
        for (id, rec) in st.metadata.xpack.iter(secure::FAMILY) {
            let Some(stored) = rec.as_str() else { continue };
            // An SMTP credential is bound to its server too, which only the update that set it
            // knew: it's taken out on a branch, otherwise left as it is.
            let settled = if secure::server_bound(id) {
                if branch && stored != INHERITED && copied(stored) { INHERITED.to_string() } else { stored.to_string() }
            } else {
                settle(sealer, branch, copied, secure::KIND, &secure::kind(cluster, id, None), stored)
            };
            if settled != stored {
                changes.push((secure::FAMILY, id.clone(), rec.clone(), Some(Value::from(settled.clone())), settled == INHERITED));
            }
        }
    }
    for (id, rec) in st.metadata.xpack.iter(watcher::WATCHES) {
        let Some(Value::Obj(w)) = rec.get("watch") else { continue };
        let inherited = branch && crate::branch::inherited_watch(cluster, st, id);
        let sealed = watcher::parse::rebound_watch(cluster, w, sealer, inherited, copied);
        if &sealed != w {
            let taken = Value::Obj(sealed.clone()).to_json().matches(INHERITED).count() > Value::Obj(w.clone()).to_json().matches(INHERITED).count();
            let mut r = rec.clone();
            if let Value::Obj(m) = &mut r {
                m.insert("watch".into(), Value::Obj(sealed));
            }
            changes.push((watcher::WATCHES, id.clone(), rec.clone(), Some(r), taken));
        }
    }
    changes
}

/// Settles every secret a cluster keeps ([`settle`]) and persists it at once: seals what's kept in
/// the clear (stored on a node without a key) with this node's key, binds to the cluster what was
/// sealed before secrets were bound, and on a branch ([`crate::branch::is_branch`]) takes out
/// what it holds of its parent's: inference endpoints' keys and inherited watches' secrets become
/// [`INHERITED`], connector and Fleet secrets (`_connector/_secret`, `_fleet/secret`) are removed.
/// A branch made before binding can't tell its own secrets from its parent's by how they're
/// sealed: those equal byte for byte to a value in the states it was copied from
/// ([`crate::ClusterConfig::lineage`]) are the parent's, the rest its own, sealed to it. With
/// nothing to compare with, every one that isn't sealed as its own counts as the parent's.
/// Snapshot repositories' credentials are sealed too. A connector's own configuration values are
/// the connectors' to seal (`xpack::entsearch::sync::adopt_existing`, bound to the cluster and the
/// connector): this never touches them.
/// Run as the cluster opens; a record changed meanwhile is left for the next open. Should it
/// fail on a cluster that isn't a branch, values sealed under the bare kind still open until the
/// next load ([`open`]).
pub async fn seal_leftovers(cluster: &Cluster) -> EsResult<Leftovers> {
    let r = settle_leftovers(cluster).await;
    if r.is_err() && !crate::branch::is_branch(cluster, &cluster.state()) {
        cluster.unbound_secrets.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    r
}

async fn settle_leftovers(cluster: &Cluster) -> EsResult<Leftovers> {
    use crate::xpack::store;
    let Some(sealer) = cluster.config.sealer.clone() else { return Ok(Leftovers::default()) };
    let st = cluster.state();
    let branch = crate::branch::is_branch(cluster, &st);
    // On a branch, first as if everything not its own were copied, noting what that takes.
    let candidates = std::cell::Cell::new(false);
    let mut changes = plan(cluster, &st, &sealer, branch, &|_| {
        candidates.set(true);
        true
    });
    if candidates.get()
        && let Some(lineage) = cluster.config.lineage.clone()
    {
        let mut values = std::collections::HashSet::new();
        for raw in lineage.sources().await {
            secret_values(&raw, &mut values);
        }
        if !values.is_empty() {
            changes = plan(cluster, &st, &sealer, branch, &|v| values.contains(v));
        }
    }
    let repos = st.metadata.repositories.values().any(|r| r.secrets.values().any(|v| !is_sealed(v)));
    drop(st);
    if changes.is_empty() && !repos {
        return Ok(Leftovers::default());
    }
    let out = Leftovers { changed: changes.len() + usize::from(repos), taken: changes.iter().filter(|c| c.4).map(|c| format!("{}/{}", c.0, c.1)).collect() };
    let now = crate::time::now_millis();
    cluster
        .update(move |st| {
            for (family, id, read, next, _) in changes {
                if st.metadata.xpack.get(family, &id) != Some(&read) {
                    continue;
                }
                match next {
                    Some(v) => {
                        store::put(st, family, &id, v, now)?;
                    }
                    None => {
                        store::remove(st, family, &id);
                    }
                }
            }
            crate::api::snapshots::seal_stored_secrets(&mut st.metadata, Some(&sealer));
            Ok(())
        })
        .await?;
    Ok(out)
}

/// What [`reseal_cluster`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Resealed {
    /// Values it sealed again with the current key.
    pub resealed: u64,
    /// Sealed values no key here opens (a key dropped too soon, or a binding that changed, as an
    /// SMTP credential's account pointed at another server): left as they are.
    pub unopened: u64,
}

/// Counts what each sealed value becomes as [`each_sealed`] goes over them.
struct Resealing<'a> {
    sealer: &'a Sealer,
    resealed: std::sync::atomic::AtomicU64,
    unopened: std::sync::atomic::AtomicU64,
}

impl Resealing<'_> {
    fn one(&self, kind: &str, stored: &mut String) {
        match self.sealer.reseal_text(kind, stored) {
            roll_keyring::Reseal::Current => {}
            roll_keyring::Reseal::Unopened => _ = self.unopened.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            roll_keyring::Reseal::New(v) => {
                *stored = v;
                self.resealed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// The records [`each_sealed`] changed (family, id, the new record) and the repositories.
type Rewritten = (Vec<(&'static str, String, crate::json::Value)>, Vec<(String, crate::meta::snapshots::Repository)>);

/// Goes over every sealed value cluster state `st` keeps, with what it's sealed as, letting `f`
/// replace it: the records of `st`'s families that `f` changed (family, id, the new record), and
/// the repositories whose credentials it changed. Every place a value is sealed into a cluster's
/// state is here; a new one goes here too (docs/search/architecture.md, "Key rotation"). In debug
/// builds a state update that leaves a sealed value in a family this doesn't go over fails
/// ([`unwalked_sealed_family`]), so a test that stores one says so.
fn each_sealed(cluster: &Cluster, st: &crate::meta::ClusterState, f: &dyn Fn(&str, &mut String)) -> Rewritten {
    each_sealed_since(cluster, st, None, f)
}

/// Debug builds: a family `st` changed of state `was` that holds a sealed value and that
/// [`each_sealed`] doesn't go over, if there is one. Such a value would never move onto a rotated
/// key (neither the cluster's reseal nor an update's would find it). [`Cluster::update`] refuses
/// to save it. Only the families the update changed are looked at, and nothing when it changed
/// none.
#[cfg(debug_assertions)]
pub(crate) fn unwalked_sealed_family(cluster: &Cluster, was: &crate::meta::ClusterState, st: &crate::meta::ClusterState) -> Option<String> {
    use crate::json::Value;
    if Arc::ptr_eq(&was.metadata.xpack, &st.metadata.xpack) {
        return None;
    }
    fn holds_sealed(v: &Value) -> bool {
        match v {
            Value::Str(s) => is_sealed(s),
            Value::Arr(a) => a.iter().any(holds_sealed),
            Value::Obj(m) => m.values().any(holds_sealed),
            _ => false,
        }
    }
    // The families the walk goes over, by going over none of them: against itself, nothing changed.
    let walked = std::cell::RefCell::new(Vec::new());
    walk(cluster, st, Some(st), &|_, _| {}, Some(&walked));
    let walked = walked.into_inner();
    st.metadata.xpack.family_names().find(|family| {
        let same = matches!((was.metadata.xpack.family_shared(family), st.metadata.xpack.family_shared(family)), (Some(a), Some(b)) if Arc::ptr_eq(&a, &b));
        !same && !walked.contains(&family.as_str()) && st.metadata.xpack.iter(family).any(|(_, rec)| holds_sealed(rec))
    }).cloned()
}

/// [`each_sealed`], leaving out what `st` holds unchanged from state `since`: the families and
/// repositories that are the very ones `since` holds. A change of a family's record copies the
/// family out of the published state first ([`crate::xpack::store::family_mut`]), and a
/// repository is replaced whole, so the same allocation is the same content.
///
/// But for notification accounts' secure settings, gone over whatever changed: a secure setting's
/// seal is bound to what other state names (an SMTP credential to its account's server: a cluster
/// setting, or a notification config in another family), so a change there can make one open
/// that no key opened before.
fn each_sealed_since(cluster: &Cluster, st: &crate::meta::ClusterState, since: Option<&crate::meta::ClusterState>, f: &dyn Fn(&str, &mut String)) -> Rewritten {
    walk(cluster, st, since, f, None)
}

/// [`each_sealed_since`]; `walked` takes the families it goes over (skipped ones too).
fn walk(cluster: &Cluster, st: &crate::meta::ClusterState, since: Option<&crate::meta::ClusterState>, f: &dyn Fn(&str, &mut String), walked: Option<&std::cell::RefCell<Vec<&'static str>>>) -> Rewritten {
    use crate::json::Value;
    use crate::xpack::{entsearch::connectors, fleet, inference, security, watcher};
    let unchanged = |family: &str| {
        family != crate::notify::secure::FAMILY
            && since.is_some_and(|was| {
                Arc::ptr_eq(&was.metadata.xpack, &st.metadata.xpack)
                    || match (was.metadata.xpack.family_shared(family), st.metadata.xpack.family_shared(family)) {
                        (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
                        (a, b) => a.is_none() && b.is_none(),
                    }
            })
    };
    let mut changed: Vec<(&'static str, String, Value)> = Vec::new();
    let mut each = |family: &'static str, rewrite: &dyn Fn(&String, &mut Value)| {
        if let Some(w) = walked {
            w.borrow_mut().push(family);
        }
        if unchanged(family) {
            return;
        }
        for (id, rec) in st.metadata.xpack.iter(family) {
            let mut next = rec.clone();
            rewrite(id, &mut next);
            if &next != rec {
                changed.push((family, id.clone(), next));
            }
        }
    };
    let str_at = |v: &mut Value, path: &[&str], kind: &str| {
        let mut at = Some(v);
        for p in path {
            at = at.and_then(|v| v.as_object_mut()).and_then(|m| m.get_mut(*p));
        }
        if let Some(Value::Str(s)) = at {
            f(kind, s);
        }
    };
    // Inference endpoints' keys and ML Commons connectors' credentials: `{key: sealed}`.
    let inference_kind = bind(cluster, inference::SECRET_KIND);
    for family in inference::SECRET_FAMILIES {
        each(family, &|_, rec| {
            if let Value::Obj(m) = rec {
                for v in m.values_mut() {
                    if let Value::Str(s) = v {
                        f(&inference_kind, s);
                    }
                }
            }
        });
    }
    // Connector and Fleet secrets: `{"sealed": …}`, bound to their id too.
    for (family, kind) in [(connectors::SECRETS, connectors::SECRET_KIND), (fleet::SECRETS, fleet::SECRET_KIND)] {
        let bound = bind(cluster, kind);
        each(family, &|id, rec| str_at(rec, &["sealed"], &format!("{bound}:{id}")));
    }
    // Connectors' own sensitive configuration values.
    let me = crate::branch::cluster_id(cluster);
    each(connectors::CONNECTORS, &|_, rec| {
        if let Value::Obj(m) = rec {
            crate::xpack::entsearch::sync::config::each_sealed(m, &me, f);
        }
    });
    // Notification channels' URLs and headers.
    {
        use crate::opensearch::notifications as n;
        let kind = bind(cluster, n::SEAL_KIND);
        each(n::CONFIGS, &|_, rec| {
            if let Some(Value::Obj(config)) = rec.as_object_mut().and_then(|m| m.get_mut("config")) {
                let _ = n::each_secret(config, &mut |s| {
                    f(&kind, s);
                    Ok(())
                });
            }
        });
    }
    // Notification accounts' secure settings, an SMTP credential bound to the server its account
    // names now (one pointed elsewhere since opens under no key: it's unopened, as it is to send).
    {
        use crate::notify::secure;
        let setting = |k: &str| st.metadata.cluster_setting(k).or_else(|| cluster.config.node_setting(k)).map(str::to_string);
        each(secure::FAMILY, &|id, rec| {
            let target = secure::target_for(st, id, &setting).ok().flatten();
            if let Value::Str(s) = rec {
                f(&secure::kind(cluster, id, target.as_deref()), s);
            }
        });
    }
    // Watches' HTTP requests (inputs, webhook actions).
    each(watcher::WATCHES, &|_, rec| {
        if let Some(Value::Obj(w)) = rec.as_object_mut().and_then(|m| m.get_mut("watch")) {
            *w = watcher::parse::resealed_watch(cluster, w, f);
        }
    });
    // Security realms' secret settings.
    each(security::realms::REALMS, &|name, rec| {
        if let Some(Value::Obj(secrets)) = rec.as_object_mut().and_then(|m| m.get_mut("secrets")) {
            for (k, v) in secrets.iter_mut() {
                if let Value::Str(s) = v {
                    f(&security::realms::secret_kind(cluster, name, k), s);
                }
            }
        }
    });
    // Browser keys' signing secrets, bound to the cluster's catalog id and the key.
    if let Some(catalog_id) = cluster.config.catalog_id.as_deref() {
        use security::{browser::METADATA, derived};
        each(security::api_keys::KEYS, &|id, rec| str_at(rec, &["metadata", METADATA, derived::DERIVE, "secret"], &derived::seal_kind(catalog_id, id)));
    }
    // Snapshot repositories' credentials.
    let mut repos = Vec::new();
    for (name, r) in st.metadata.repositories.iter() {
        if since.is_some_and(|was| was.metadata.repositories.get(name).is_some_and(|o| Arc::ptr_eq(o, r))) {
            continue;
        }
        let kind = crate::api::snapshots::secret_kind(&r.ty);
        let mut next = (**r).clone();
        for v in next.secrets.values_mut() {
            f(kind, v);
        }
        if next.secrets != r.secrets {
            repos.push((name.clone(), next));
        }
    }
    (changed, repos)
}

/// Seals again with the current key every value the cluster's state keeps that only an older key
/// opens (docs/secrets.md, "Key rotation"), in one state update (on its owner: the node it's
/// loaded on). Nothing unless the node is rotating
/// ([`Sealer::rotating`]). The update goes over the state as it is then: a value written since the
/// look before it is the current key's already. A value no key opens is counted, never an error.
pub async fn reseal_cluster(cluster: &Cluster) -> EsResult<Resealed> {
    let Some(sealer) = cluster.config.sealer.clone().filter(|s| s.rotating()) else { return Ok(Resealed::default()) };
    let r = Resealing { sealer: &sealer, resealed: Default::default(), unopened: Default::default() };
    let (changed, repos) = each_sealed(cluster, &cluster.state(), &|k, s| r.one(k, s));
    if changed.is_empty() && repos.is_empty() {
        return Ok(Resealed { resealed: 0, unopened: r.unopened.load(std::sync::atomic::Ordering::Relaxed) });
    }
    cluster.update(|st| Ok(reseal_state(cluster, st))).await
}

/// Seals again with the current key what cluster state `st` holds under an older one, on a node
/// that's rotating: all of it (the cluster's reseal, [`reseal_cluster`]).
pub(crate) fn reseal_state(cluster: &Cluster, st: &mut crate::meta::ClusterState) -> Resealed {
    reseal_since(cluster, None, st)
}

/// [`reseal_state`] for what `st` changed of state `was`. Every state update runs it on the state
/// it's about to save ([`Cluster::update`]), so no update saves a value under the previous key:
/// one that carries a value it read before the cluster's reseal (a watch kept by `if_seq_no`, an
/// inference endpoint's secrets across its validation, a realm's kept secret) never puts the
/// previous key's value back after it. What an update didn't touch is as `was` has it, which is
/// the cluster's reseal's to do: an update that touches nothing sealed walks only the
/// notification accounts' secure settings (a handful a cluster), whose seals are bound to state
/// outside their family ([`each_sealed_since`]).
pub(crate) fn reseal_changed(cluster: &Cluster, was: &crate::meta::ClusterState, st: &mut crate::meta::ClusterState) -> Resealed {
    reseal_since(cluster, Some(was), st)
}

fn reseal_since(cluster: &Cluster, since: Option<&crate::meta::ClusterState>, st: &mut crate::meta::ClusterState) -> Resealed {
    let Some(sealer) = cluster.config.sealer.clone().filter(|s| s.rotating()) else { return Resealed::default() };
    let r = Resealing { sealer: &sealer, resealed: Default::default(), unopened: Default::default() };
    let (changed, repos) = each_sealed_since(cluster, st, since, &|k, s| r.one(k, s));
    for (family, id, rec) in changed {
        crate::xpack::store::family_mut(st, family).insert(id, rec);
    }
    for (name, repo) in repos {
        st.metadata.repositories.insert(name, Arc::new(repo));
    }
    Resealed { resealed: r.resealed.load(std::sync::atomic::Ordering::Relaxed), unopened: r.unopened.load(std::sync::atomic::Ordering::Relaxed) }
}

/// The value of an entry [`seal_value`] made.
pub fn open_value(cluster: &Cluster, kind: &str, entry: &crate::json::Value) -> EsResult<crate::json::Value> {
    let Some(sealed) = entry.get("sealed").and_then(crate::json::Value::as_str) else {
        return Ok(entry.get("value").cloned().unwrap_or(crate::json::Value::Null));
    };
    let text = open(cluster, kind, sealed)?;
    crate::json::parse(text.as_bytes()).ok().flatten().ok_or_else(|| EsError::new(500, "illegal_state_exception", format!("a sealed {kind} holds no value")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_values_open_only_under_their_key_and_kind() {
        let a = Sealer::from_secret("0123456789abcdef0123456789abcdef-a").unwrap();
        let b = Sealer::from_secret("0123456789abcdef0123456789abcdef-b").unwrap();
        let s = a.seal("watch password", "hunter2");
        assert!(is_sealed(&s) && !s.contains("hunter2"));
        assert_ne!(s, a.seal("watch password", "hunter2"), "a fresh nonce per value");
        let body = s.strip_prefix(PREFIX).unwrap();
        assert_eq!(a.open("watch password", body).as_deref(), Some("hunter2"));
        assert_eq!(a.open("connector secret", body), None);
        assert_eq!(b.open("watch password", body), None);
        assert!(Sealer::from_secret("short").is_none());
    }

    /// What a cluster with a key stores is sealed, and still works where it's used: a watch's
    /// password and `Authorization` header, a connector secret.
    #[tokio::test]
    async fn stored_secrets_are_sealed() {
        use crate::cluster::{ClusterConfig, MemoryStore};
        let mut cfg = ClusterConfig::new("c");
        cfg.sealer = Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let call = |method: &str, uri: &str, body: &str| {
            let req = if body.is_empty() { crate::EsRequest::new(method, uri) } else { crate::EsRequest::json(method, uri, body.to_string()) };
            crate::rest::handle(&c, req)
        };
        let watch = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"http":{"request":{"url":"http://h.example/x","auth":{"basic":{"username":"u","password":"pw-1"}},"headers":{"Authorization":"Bearer tok-2"}}}},"actions":{}}"#;
        assert_eq!(call("PUT", "/_watcher/watch/w?active=false", watch).await.status, 201);
        let r = call("POST", "/_connector/_secret", r#"{"value":"conn-3"}"#).await;
        let id = crate::json::parse(&r.body).unwrap().unwrap().get("id").and_then(crate::json::Value::as_str).unwrap().to_string();
        let state = format!("{:?}", c.state().metadata.xpack);
        for secret in ["pw-1", "tok-2", "conn-3"] {
            assert!(!state.contains(secret), "{secret} stored in the clear");
        }
        assert!(state.contains(PREFIX));
        let got = call("GET", &format!("/_connector/_secret/{id}"), "").await;
        assert!(String::from_utf8_lossy(&got.body).contains("conn-3"));
        let shown = call("GET", "/_watcher/watch/w", "").await;
        assert!(!String::from_utf8_lossy(&shown.body).contains(PREFIX), "redacted, not sealed text");
        // A sealed value copied from elsewhere (another cluster under the same key) is never
        // taken as the password: the watch is refused, and nothing of it stored.
        let planted = Sealer::from_secret("0123456789abcdef0123456789abcdef-k").unwrap().seal(super::super::xpack::watcher::http::PASSWORD_KIND, "victim-pw");
        let watch2 = watch.replace("pw-1", &planted);
        let r = call("PUT", "/_watcher/watch/w2?active=false", &watch2).await;
        assert!(r.status == 400 && String::from_utf8_lossy(&r.body).contains("found a sealed value"), "{}", String::from_utf8_lossy(&r.body));
        let state = format!("{:?}", c.state().metadata.xpack);
        assert!(!state.contains(&planted), "the planted sealed value is not stored as it was");
    }

    /// A node without a key refuses the secrets clients give; one that gains a key seals, as the
    /// cluster opens, what a keyless node that opted in kept in the clear, and saves it at once.
    #[tokio::test]
    async fn keyless_nodes_refuse_and_keyed_ones_seal_leftovers() {
        use crate::cluster::{ClusterConfig, MemoryStore, MetaStore};
        let store = Arc::new(MemoryStore::new());
        async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> crate::EsResponse {
            crate::rest::handle(c, crate::EsRequest::json(method, uri, body.to_string())).await
        }
        let watch = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"http":{"request":{"url":"http://h.example/x","auth":{"basic":{"username":"u","password":"pw-1"}}}}},"actions":{}}"#;
        let c = Cluster::open(ClusterConfig::new("c"), store.clone()).await.unwrap();
        for (uri, body) in [("/_connector/_secret", r#"{"value":"conn-3"}"#), ("/_watcher/watch/w?active=false", watch)] {
            let r = call(&c, if uri.contains("watch") { "PUT" } else { "POST" }, uri, body).await;
            assert!(r.status == 400 && String::from_utf8_lossy(&r.body).contains("ROLL_SECRET_KEY"), "{uri}: {}", String::from_utf8_lossy(&r.body));
        }
        drop(c);
        let c = Cluster::open(ClusterConfig { unsealed_secrets: true, ..ClusterConfig::new("c") }, store.clone()).await.unwrap();
        assert_eq!(call(&c, "PUT", "/_watcher/watch/w?active=false", watch).await.status, 201);
        let r = call(&c, "POST", "/_connector/_secret", r#"{"value":"conn-3"}"#).await;
        let id = crate::json::parse(&r.body).unwrap().unwrap().get("id").and_then(crate::json::Value::as_str).unwrap().to_string();
        assert_eq!(call(&c, "POST", "/_fleet/secret", r#"{"value":"fleet-4"}"#).await.status, 200);
        drop(c);
        let mut cfg = ClusterConfig::new("c");
        cfg.sealer = Sealer::from_secret("0123456789abcdef0123456789abcdef-k");
        let c = Cluster::open(cfg, store.clone()).await.unwrap();
        assert_eq!(seal_leftovers(&c).await.unwrap().changed, 3);
        let saved = String::from_utf8_lossy(&store.load().await.unwrap().unwrap()).into_owned();
        for secret in ["pw-1", "conn-3", "fleet-4"] {
            assert!(!saved.contains(secret), "{secret} still in the clear in the saved state");
        }
        let got = call(&c, "GET", &format!("/_connector/_secret/{id}"), "").await;
        assert!(String::from_utf8_lossy(&got.body).contains("conn-3"), "still opens");
        assert_eq!(seal_leftovers(&c).await.unwrap().changed, 0);
        // One sealed before secrets were bound to their cluster is bound to it as it opens.
        let bare = Sealer::from_secret("0123456789abcdef0123456789abcdef-k").unwrap().seal("connector secret", "\"bare-5\"");
        c.update(move |st| crate::xpack::store::put(st, crate::xpack::entsearch::connectors::SECRETS, "old", crate::obj! { "sealed" => bare }, 0).map(drop)).await.unwrap();
        assert_eq!(seal_leftovers(&c).await.unwrap().changed, 1);
        let got = call(&c, "GET", "/_connector/_secret/old", "").await;
        assert!(String::from_utf8_lossy(&got.body).contains("bare-5"), "{}", String::from_utf8_lossy(&got.body));
    }

    /// After a key rotation, a cluster's owner seals again with the new key what only the previous
    /// key opens (a watch's password and header, connector, Fleet and secure-setting secrets, a
    /// repository's credentials), and it all opens once the previous key is gone.
    #[tokio::test]
    async fn a_rotation_reseals_what_the_previous_key_sealed() {
        use crate::cluster::{ClusterConfig, MemoryStore};
        use zeroize::Zeroizing;
        let (old, new) = ("0123456789abcdef0123456789abcdef-old", "0123456789abcdef0123456789abcdef-new");
        let store = Arc::new(MemoryStore::new());
        let open = |sealer: Option<Arc<Sealer>>| {
            let store = store.clone();
            async move {
                let mut cfg = ClusterConfig::new("c");
                cfg.catalog_id = Some("srch_c".into());
                cfg.sealer = sealer;
                Cluster::open(cfg, store).await.unwrap()
            }
        };
        async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> crate::EsResponse {
            crate::rest::handle(c, crate::EsRequest::json(method, uri, body.to_string())).await
        }
        let c = open(Sealer::from_secret(old)).await;
        let watch = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"http":{"request":{"url":"http://h.example/x","auth":{"basic":{"username":"u","password":"pw-1"}},"headers":{"Authorization":"Bearer tok-2"}}}},"actions":{}}"#;
        assert_eq!(call(&c, "PUT", "/_watcher/watch/w?active=false", watch).await.status, 201);
        let r = call(&c, "POST", "/_connector/_secret", r#"{"value":"conn-3"}"#).await;
        let id = crate::json::parse(&r.body).unwrap().unwrap().get("id").and_then(crate::json::Value::as_str).unwrap().to_string();
        assert_eq!(call(&c, "POST", "/_fleet/secret", r#"{"value":"fleet-4"}"#).await.status, 200);
        let r = call(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.slack.account.ops.secure_url":"https://hooks.example/slack-5"}}"#).await;
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        // A repository's credentials as `PUT _snapshot` keeps them (registering one checks the
        // bucket, which a test doesn't reach).
        let sealer = c.config.sealer.clone().unwrap();
        let kind = crate::api::snapshots::secret_kind("s3");
        let secrets = [("access_key", "ak-6"), ("secret_key", "sk-7")].into_iter().map(|(k, v)| (k.to_string(), sealer.seal_text(kind, v))).collect();
        let repo = crate::meta::snapshots::Repository { ty: "s3".into(), settings: Default::default(), secrets, refs_by: None };
        c.update(move |st| Ok(st.metadata.repositories.insert("r".into(), Arc::new(repo)))).await.unwrap();
        drop(c);
        // What the new key alone opens of the state: nothing yet.
        let count = |c: &Cluster, sealer: &Sealer| {
            let r = Resealing { sealer, resealed: Default::default(), unopened: Default::default() };
            each_sealed(c, &c.state(), &|k, s| r.one(k, s));
            (r.resealed.load(std::sync::atomic::Ordering::Relaxed), r.unopened.load(std::sync::atomic::Ordering::Relaxed))
        };
        let alone = Sealer::from_secret(new).unwrap();
        let held = open(Sealer::from_secret(old)).await;
        let n = count(&held, &alone).1;
        assert_eq!(n, 8, "the watch's password, header and path, the connector's, Fleet's, the secure setting and two credentials");
        drop(held);

        let z = |k: &str| Zeroizing::new(k.to_string());
        let rotated = Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(new), Some(z(old)), None).unwrap()).unwrap();
        assert!(rotated.rotating() && rotated.key_id() == alone.key_id() && rotated.opening_ids().len() == 2);
        let c = open(Some(rotated)).await;
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed { resealed: n, unopened: 0 });
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed::default(), "nothing left under the previous key");
        drop(c);
        // A node with the old key alone (or a value no key opens) counts it, never fails.
        let c = open(Some(alone.clone())).await;
        assert_eq!(count(&c, &alone), (0, 0), "every value opens with the new key alone");
        let got = call(&c, "GET", &format!("/_connector/_secret/{id}"), "").await;
        assert!(String::from_utf8_lossy(&got.body).contains("conn-3"), "{}", String::from_utf8_lossy(&got.body));
        assert_eq!(count(&c, &Sealer::from_secret(old).unwrap()).1, n, "and none with the old one");
    }

    const OLD: &str = "0123456789abcdef0123456789abcdef-old";
    const NEW: &str = "0123456789abcdef0123456789abcdef-new";

    /// A sealer after the rotation from [`OLD`] to [`NEW`].
    fn rotated() -> Arc<Sealer> {
        let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
        Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(NEW), Some(z(OLD)), None).unwrap()).unwrap()
    }

    async fn open_on(store: &Arc<crate::cluster::MemoryStore>, sealer: Option<Arc<Sealer>>) -> Cluster {
        let mut cfg = crate::cluster::ClusterConfig::new("c");
        cfg.catalog_id = Some("srch_c".into());
        cfg.sealer = sealer;
        // An inference endpoint a test can store: the test service, saved without calling it.
        cfg.node_settings.push((crate::xpack::inference::services::TEST_SERVICES.into(), "true".into()));
        cfg.node_settings.push(("xpack.inference.skip_validate_and_start".into(), "true".into()));
        Cluster::open(cfg, store.clone()).await.unwrap()
    }

    async fn send(c: &Cluster, method: &str, uri: &str, body: &str) -> crate::EsResponse {
        crate::rest::handle(c, crate::EsRequest::json(method, uri, body.to_string())).await
    }

    /// An update that keeps a stored secret never puts the previous key's value back after the
    /// cluster's reseal. A watch edited as `GET` showed it (its secrets redacted, `if_seq_no`)
    /// reads the stored value before its state update, and the reseal doesn't move the watch's
    /// `_seq_no`: prepared before the reseal and saved after it, the update still leaves nothing
    /// under the previous key, because every state update on a rotating node reseals what it
    /// saves.
    #[tokio::test]
    async fn an_update_that_keeps_a_secret_never_undoes_the_reseal() {
        let store = Arc::new(crate::cluster::MemoryStore::new());
        let watch = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"http":{"request":{"url":"http://h.example/x","auth":{"basic":{"username":"u","password":"pw-1"}}}}},"actions":{}}"#;
        let c = open_on(&store, Sealer::from_secret(OLD)).await;
        assert_eq!(send(&c, "PUT", "/_watcher/watch/w?active=false", watch).await.status, 201);
        drop(c);

        let c = open_on(&store, Some(rotated())).await;
        let got = send(&c, "GET", "/_watcher/watch/w", "").await;
        let got = crate::json::parse(&got.body).unwrap().unwrap();
        let seq = got.get("_seq_no").and_then(crate::json::Value::as_i64).unwrap();
        // As a client edits a watch: what GET showed (its secrets redacted), put back as it is.
        let (uri, body) = (format!("/_watcher/watch/w?active=false&if_seq_no={seq}&if_primary_term=1"), got.get("watch").unwrap().to_json());
        assert!(body.contains("::es_redacted::"), "{body}");
        // State updates wait here. The reseal has looked (an old-key value: it goes to its update)
        // and queues first; the client's update has read the stored watch and queues behind it.
        let gate = c.hold_changes().await;
        let (first, put, ()) = tokio::join!(reseal_cluster(&c), send(&c, "PUT", &uri, &body), async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(gate);
        });
        let first = first.unwrap();
        assert!(first.resealed >= 1 && first.unopened == 0, "the reseal ran and moved the watch's values: {first:?}");
        assert_eq!(put.status, 200, "the update passed its if_seq_no check after the reseal: {}", String::from_utf8_lossy(&put.body));
        // The cluster is recorded as resealed now (`search-control`'s `reseal_in_turn`).
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed::default(), "a value under the previous key is in the state after the reseal that gets recorded");
        drop(c);
        // The previous key gone: the watch's password still opens, and it's the one it kept.
        let alone = Sealer::from_secret(NEW).unwrap();
        let c = open_on(&store, Some(alone.clone())).await;
        let r = Resealing { sealer: &alone, resealed: Default::default(), unopened: Default::default() };
        each_sealed(&c, &c.state(), &|k, s| r.one(k, s));
        assert_eq!(r.unopened.load(std::sync::atomic::Ordering::Relaxed), 0, "every value opens with the new key alone");
    }

    async fn ok(c: &Cluster, method: &str, uri: &str, body: &str) {
        let r = send(c, method, uri, body).await;
        assert!(r.status == 200 || r.status == 201, "{method} {uri}: {} {}", r.status, String::from_utf8_lossy(&r.body));
    }

    /// One of everything the handlers seal into an Elasticsearch-flavor cluster's state: a watch's
    /// password, header and path, a connector secret, a Fleet secret, a secure setting, a JWT
    /// realm's key, an inference endpoint's key and a repository's two credentials. A new place a
    /// value is sealed gets a line here.
    async fn one_of_everything_sealed(c: &Cluster) {
        let watch = r#"{"trigger":{"schedule":{"interval":"1h"}},"input":{"http":{"request":{"url":"http://h.example/x","auth":{"basic":{"username":"u","password":"pw-1"}},"headers":{"Authorization":"Bearer tok-2"}}}},"actions":{}}"#;
        ok(c, "PUT", "/_watcher/watch/w?active=false", watch).await;
        ok(c, "POST", "/_connector/_secret", r#"{"value":"conn-3"}"#).await;
        ok(c, "POST", "/_fleet/secret", r#"{"value":"fleet-4"}"#).await;
        ok(c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.slack.account.ops.secure_url":"https://hooks.example/slack-5"}}"#).await;
        let realm = r#"{"type":"jwt","order":1,"allowed_issuer":"https://idp.test","allowed_audiences":["svc"],"allowed_signature_algorithms":["HS256"],"hmac_key":"0123456789abcdef0123456789abcdef-hmac","claims.groups":"groups","client_authentication.type":"none"}"#;
        ok(c, "PUT", "/_roll/security/realm/idp", realm).await;
        ok(c, "PUT", "/_inference/sparse_embedding/ep", r#"{"service":"test_service","service_settings":{"model":"m","api_key":"inf-8"}}"#).await;
        // A repository's credentials as `PUT _snapshot` keeps them (registering one checks the
        // bucket, which a test doesn't reach).
        let sealer = c.config.sealer.clone().unwrap();
        let kind = crate::api::snapshots::secret_kind("s3");
        let secrets = [("access_key", "ak-6"), ("secret_key", "sk-7")].into_iter().map(|(k, v)| (k.to_string(), sealer.seal_text(kind, v))).collect();
        let repo = crate::meta::snapshots::Repository { ty: "s3".into(), settings: Default::default(), secrets, refs_by: None };
        c.update(move |st| Ok(st.metadata.repositories.insert("r".into(), Arc::new(repo)))).await.unwrap();
    }

    /// Whatever an update puts back after the cluster's reseal is sealed again: one update that
    /// puts back every record of every family and every repository as the state held them before
    /// the reseal (the previous key's values) leaves nothing under the previous key, a realm's key
    /// and an inference endpoint's among them. And the reseal's walk visits every sealed value
    /// the saved state holds.
    #[tokio::test]
    async fn every_sealed_value_put_back_after_the_reseal_is_sealed_again() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let store = Arc::new(crate::cluster::MemoryStore::new());
        let c = open_on(&store, Sealer::from_secret(OLD)).await;
        one_of_everything_sealed(&c).await;
        drop(c);
        let c = open_on(&store, Some(rotated())).await;
        let before = c.state();
        // What the walk visits against what the saved state holds sealed.
        let visited = AtomicU64::new(0);
        each_sealed(&c, &before, &|_, s| {
            if is_sealed(s) {
                visited.fetch_add(1, Relaxed);
            }
        });
        let in_state = before.to_json().to_json().matches(PREFIX).count() as u64;
        assert_eq!(in_state, 10, "the fixture's ten values, sealed");
        assert_eq!(visited.load(Relaxed), in_state, "a sealed value in the state that each_sealed doesn't visit");
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed { resealed: in_state, unopened: 0 });
        let b = before.clone();
        c.update(move |st| {
            for family in b.metadata.xpack.family_names() {
                for (id, rec) in b.metadata.xpack.iter(family) {
                    crate::xpack::store::family_mut(st, family).insert(id.clone(), rec.clone());
                }
            }
            for (n, r) in b.metadata.repositories.iter() {
                // The very Arc the state before the reseal held.
                st.metadata.repositories.insert(n.clone(), r.clone());
            }
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed::default(), "the put-back left values under the previous key");
        drop(c);
        let alone = Sealer::from_secret(NEW).unwrap();
        let c = open_on(&store, Some(alone.clone())).await;
        let r = Resealing { sealer: &alone, resealed: Default::default(), unopened: Default::default() };
        each_sealed(&c, &c.state(), &|k, s| r.one(k, s));
        assert_eq!(r.unopened.load(Relaxed), 0, "every value opens with the new key alone");
    }

    /// An SMTP credential is bound to its account's server, which is a cluster setting: pointed
    /// elsewhere it opens under no key (unopened at the cluster's reseal). The update that points
    /// the account back changes no sealed family, and still seals the credential again: it opens
    /// from then on, and never with the previous key only.
    #[tokio::test]
    async fn an_smtp_credential_pointed_back_after_the_reseal_is_sealed_again() {
        let store = Arc::new(crate::cluster::MemoryStore::new());
        let c = open_on(&store, Sealer::from_secret(OLD)).await;
        ok(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.email.account.m.smtp.host":"a.example","xpack.notification.email.account.m.smtp.secure_password":"smtp-9"}}"#).await;
        ok(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.email.account.m.smtp.host":"b.example"}}"#).await;
        drop(c);
        let c = open_on(&store, Some(rotated())).await;
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed { resealed: 0, unopened: 1 });
        ok(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.email.account.m.smtp.host":"a.example"}}"#).await;
        assert_eq!(reseal_cluster(&c).await.unwrap(), Resealed::default(), "the credential opens again, with the previous key only");
    }

    /// Debug builds: an update that leaves a sealed value in a family the reseal's walk doesn't
    /// go over is refused, so a new place a value is sealed can't be left out of the walk.
    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn an_update_sealing_into_a_family_the_reseal_doesnt_walk_is_refused() {
        let store = Arc::new(crate::cluster::MemoryStore::new());
        let c = open_on(&store, Sealer::from_secret(NEW)).await;
        let sealed = c.config.sealer.clone().unwrap().seal_text("made up", "v");
        let put = |family: &'static str, v: String| c.update(move |st| Ok(crate::xpack::store::family_mut(st, family).insert("x".into(), crate::obj! { "nested" => crate::obj! { "secret" => v } })));
        let refused = put("made.up", sealed.clone()).await.unwrap_err();
        assert!(refused.reason().contains("[made.up]") && !refused.reason().contains(&sealed), "{}", refused.reason());
        assert!(c.state().metadata.xpack.get("made.up", "x").is_none(), "nothing of it saved");
        // The same family without a sealed value, and a sealed one where the walk goes.
        put("made.up", "plain".into()).await.unwrap();
        put(crate::xpack::fleet::SECRETS, sealed).await.unwrap();
    }

    /// What resealing in every state update costs on a rotating node (while the previous key is
    /// set): one update of a cluster with 30 indices, 200 API keys, 20 watches, 6 connector and
    /// Fleet secrets, a secure setting and a repository, everything already under the new key, on
    /// a node that isn't rotating and on one that is. An update that touches nothing sealed, one
    /// that changes the watches' family and one that changes the API keys'; and a walk over all
    /// of the state's sealed values, which is what each would cost if updates went over everything.
    /// `cargo test --release -p search-es --lib reseal_in_every_update_cost -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn reseal_in_every_update_cost() {
        use crate::cluster::MetaStore;
        let store = Arc::new(crate::cluster::MemoryStore::new());
        let c = open_on(&store, Sealer::from_secret(NEW)).await;
        for i in 0..30 {
            let mapping = r#"{"mappings":{"properties":{"title":{"type":"text"},"tags":{"type":"keyword"},"at":{"type":"date"},"n":{"type":"long"},"body":{"type":"text","fields":{"raw":{"type":"keyword","ignore_above":256}}}}}}"#;
            assert_eq!(send(&c, "PUT", &format!("/logs-{i}"), mapping).await.status, 200);
        }
        for i in 0..200 {
            let key = format!(r#"{{"name":"app-{i}","role_descriptors":{{"r":{{"indices":[{{"names":["logs-*"],"privileges":["read"]}}]}}}}}}"#);
            assert_eq!(send(&c, "POST", "/_security/api_key", &key).await.status, 200);
        }
        for i in 0..20 {
            let watch = format!(
                r#"{{"trigger":{{"schedule":{{"interval":"1h"}}}},"input":{{"http":{{"request":{{"url":"http://h{i}.example/x","auth":{{"basic":{{"username":"u","password":"pw-{i}"}}}},"headers":{{"Authorization":"Bearer tok-{i}"}}}}}}}},"actions":{{}}}}"#
            );
            assert_eq!(send(&c, "PUT", &format!("/_watcher/watch/w{i}?active=false"), &watch).await.status, 201);
        }
        for i in 0..3 {
            assert_eq!(send(&c, "POST", "/_connector/_secret", &format!(r#"{{"value":"conn-{i}"}}"#)).await.status, 200);
            assert_eq!(send(&c, "POST", "/_fleet/secret", &format!(r#"{{"value":"fleet-{i}"}}"#)).await.status, 200);
        }
        assert_eq!(send(&c, "PUT", "/_cluster/settings", r#"{"persistent":{"xpack.notification.slack.account.ops.secure_url":"https://hooks.example/slack"}}"#).await.status, 200);
        let sealer = c.config.sealer.clone().unwrap();
        let kind = crate::api::snapshots::secret_kind("s3");
        let secrets = [("access_key", "ak"), ("secret_key", "sk")].into_iter().map(|(k, v)| (k.to_string(), sealer.seal_text(kind, v))).collect();
        let repo = crate::meta::snapshots::Repository { ty: "s3".into(), settings: Default::default(), secrets, refs_by: None };
        c.update(move |st| Ok(st.metadata.repositories.insert("r".into(), Arc::new(repo)))).await.unwrap();
        drop(c);
        let saved = store.load().await.unwrap().unwrap();

        // The same saved state under a node that isn't rotating, and under one that is.
        let on_copy = |sealer: Option<Arc<Sealer>>| {
            let saved = saved.clone();
            async move {
                let store = Arc::new(crate::cluster::MemoryStore::new());
                store.save(0, saved).await.unwrap();
                open_on(&store, sealer).await
            }
        };
        let (plain, rotating) = (on_copy(Sealer::from_secret(NEW)).await, on_copy(Some(rotated())).await);
        let values = {
            let n = std::sync::atomic::AtomicU64::new(0);
            each_sealed(&rotating, &rotating.state(), &|_, _| _ = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            n.into_inner()
        };
        const UPDATES: u32 = 200;
        /// One update's time; `family`: it changes that family (copied out of the published
        /// state, as any change of one of its records does).
        async fn per_update(c: &Cluster, family: Option<&'static str>) -> std::time::Duration {
            let t = std::time::Instant::now();
            for _ in 0..UPDATES {
                c.update(|st| {
                    if let Some(f) = family {
                        crate::xpack::store::family_mut(st, f);
                    }
                    Ok(())
                })
                .await
                .unwrap();
            }
            t.elapsed() / UPDATES
        }
        let kinds = [("nothing sealed", None), ("the watches", Some(crate::xpack::watcher::WATCHES)), ("the API keys", Some(crate::xpack::security::api_keys::KEYS))];
        // Interleaved, the fastest of three rounds each (the host is shared).
        let mut took = [(std::time::Duration::MAX, std::time::Duration::MAX); 3];
        for _ in 0..3 {
            for (i, (_, family)) in kinds.iter().enumerate() {
                took[i].0 = took[i].0.min(per_update(&plain, *family).await);
                took[i].1 = took[i].1.min(per_update(&rotating, *family).await);
            }
        }
        let mut walk = std::time::Duration::MAX;
        for _ in 0..3 {
            let mut st = (*rotating.state()).clone();
            let t = std::time::Instant::now();
            for _ in 0..UPDATES {
                assert_eq!(reseal_state(&rotating, &mut st), Resealed::default());
            }
            walk = walk.min(t.elapsed() / UPDATES);
        }
        println!("state {} bytes, {values} sealed values; a walk over all of them {walk:?}", saved.len());
        for ((what, _), (a, b)) in kinds.iter().zip(took) {
            println!("one update that changes {what}: {a:?} not rotating, {b:?} rotating ({:+.1}%)", (b.as_secs_f64() / a.as_secs_f64() - 1.0) * 100.0);
        }
    }
}
