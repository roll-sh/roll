//! API keys: create, grant, cross-cluster keys, get, query, update, invalidate, and
//! authentication by `Authorization: ApiKey base64(id:secret)`.
//!
//! A key is stored with its owner, its own role descriptors and a snapshot of its owner's role
//! descriptors at creation (`limited_by`): its permissions are the intersection, as in
//! Elasticsearch. The secret (16 random bytes) is kept only as a salted SHA-256.

use std::sync::Arc;
use super::query::{self, QueryRequest};
use super::{AuthKind, Principal};
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::units::TimeValue;
use crate::xpack::store;

pub const KEYS: &str = "security.api_key";

/// The `metadata` of API key `id` (`None`: no such key).
pub fn metadata(cluster: &Cluster, id: &str) -> Option<Value> {
    cluster.state().metadata.xpack.get(KEYS, id).and_then(|k| k.get("metadata").cloned())
}

/// The id of an API key presented to `cluster`: as is, or `<id>@<cluster>` (the `encoded` a new
/// key is answered with, which roll's nodes route at any address) naming this cluster. `None`:
/// it names another cluster, whose key this never is (a branch holds copies of its parent's).
fn presented_id<'a>(cluster: &Cluster, id: &'a str) -> Option<&'a str> {
    match id.rsplit_once('@') {
        None => Some(id),
        Some((id, named)) => (named == cluster.name && !id.is_empty()).then_some(id),
    }
}

/// Authenticates the value of an `ApiKey` header.
pub fn authenticate(cluster: &Cluster, value: &str) -> EsResult<Principal> {
    let st = cluster.state();
    let (id, k) = check(&cluster.name, st.metadata.xpack.family(KEYS), value)?;
    Ok(principal_of(&id, k))
}

/// The cluster `name`'s API keys as stored (`keys`: their records, with each secret's hash and
/// never a secret), checking `value` (an `ApiKey` header's): the key and its record when it
/// verifies.
fn check<'a>(name: &str, keys: Option<&'a crate::xpack::store::Family>, value: &str) -> EsResult<(String, &'a Value)> {
    let decoded = super::b64_decode(value).map_err(|e| super::unauthorized_credentials(format!("API key: {e}")))?;
    let text = String::from_utf8_lossy(&decoded).into_owned();
    let Some((id, secret)) = text.split_once(':').filter(|(i, s)| !i.is_empty() && !s.is_empty()) else {
        return Err(super::unauthorized_credentials("API key: invalid ApiKey value"));
    };
    let id = match id.rsplit_once('@') {
        None => id,
        Some((id, named)) if named == name && !id.is_empty() => id,
        Some(_) => return Err(super::unauthorized_credentials(format!("API key: unable to find apikey with id {id}"))),
    };
    let Some(k) = keys.and_then(|f| f.get(id)) else {
        return Err(super::unauthorized_credentials(format!("API key: unable to find apikey with id {id}")));
    };
    if k.get("invalidated").and_then(Value::as_bool) == Some(true) {
        return Err(super::unauthorized_credentials(format!("API key: api key [{id}] has been invalidated")));
    }
    if let Some(exp) = k.get("expiration").and_then(Value::as_i64)
        && exp <= crate::time::now_millis()
    {
        return Err(super::unauthorized_credentials("API key: api key is expired"));
    }
    if let Some(why) = maker_problem(keys, k, crate::time::now_millis()) {
        return Err(super::unauthorized_credentials(format!("API key: api key [{id}] can no longer act: {why}")));
    }
    let hash = k.get("hash").and_then(Value::as_str).unwrap_or_default();
    if !super::verify_secret(secret, hash) {
        return Err(super::unauthorized_credentials(format!("API key: invalid credentials for API key [{id}]")));
    }
    // A cross-cluster key only connects remote clusters, never REST clients. (Elasticsearch
    // checks the type before the secret; checking it after tells nothing to a caller that
    // only knows the id.)
    if let Some(ty) = k.get("type").and_then(Value::as_str).filter(|t| *t != "rest") {
        return Err(super::unauthorized(format!("authentication expected API key type of [rest], but API key [{id}] has type [{ty}]")));
    }
    Ok((id.to_string(), k))
}

/// Why a key an API key made ([`MADE_BY`]) can no longer act: a key that made it, at any
/// remove, is gone, invalidated or expired. Revoking a key revokes what it made, as revoking
/// a derived key's parent does ([`super::derived`]): a leaked key that may make keys would
/// otherwise leave live keys behind its rotation, which its owner couldn't see (review 5 of
/// #2796, M1). `None`: it may, or no key made it. Asked wherever a key acts: when it
/// authenticates ([`check`], a linked cluster's too), when a job stored as it runs
/// ([`crate::xpack::internal::principal_problem`]), and where its descriptors count as a
/// restriction ([`super::named`]).
pub(crate) fn maker_problem(keys: Option<&crate::xpack::store::Family>, k: &Value, now_ms: i64) -> Option<String> {
    let mut maker = k.get(MADE_BY).and_then(Value::as_str);
    for _ in 0..64 {
        let id = maker?;
        let Some(m) = keys.and_then(|f| f.get(id)) else { return Some(format!("the API key that made it [{id}] no longer exists")) };
        if m.get("invalidated").and_then(Value::as_bool) == Some(true) {
            return Some(format!("the API key that made it [{id}] has been invalidated"));
        }
        if m.get("expiration").and_then(Value::as_i64).is_some_and(|exp| exp <= now_ms) {
            return Some(format!("the API key that made it [{id}] has expired"));
        }
        maker = m.get(MADE_BY).and_then(Value::as_str);
    }
    Some("it was made through too many API keys".into())
}

/// What verifies a cluster's own REST API keys while it sleeps (an Elasticsearch-flavor
/// cluster's, `None` otherwise): its keys' records as the loaded cluster held them, shared, so a
/// node that unloads a cluster at its spend cap can tell the cluster's own clients why it refuses
/// them, and anyone else only what a missing cluster answers. Hashes, never a secret.
#[derive(Clone)]
pub struct KeyRecords {
    cluster: Arc<str>,
    keys: Option<Arc<crate::xpack::store::Family>>,
}

impl KeyRecords {
    pub fn of(cluster: &Cluster) -> Option<KeyRecords> {
        (cluster.dialect == crate::cluster::Dialect::Elasticsearch)
            .then(|| KeyRecords { cluster: Arc::from(cluster.name.as_str()), keys: cluster.state().metadata.xpack.family_shared(KEYS) })
    }

    /// Whether `header` (an `Authorization` value) is one of these keys, valid and unexpired.
    pub fn verifies(&self, header: &str) -> bool {
        let Some((scheme, value)) = header.trim().split_once(' ') else { return false };
        let value = value.trim();
        scheme.eq_ignore_ascii_case("apikey") && !super::derived::is_derived(value) && check(&self.cluster, self.keys.as_deref(), value).is_ok()
    }
}

/// The principal stored API key `id` (`k`) authenticates as.
pub(super) fn principal_of(id: &str, k: &Value) -> Principal {
    Principal {
        username: k.get("username").map(Value::to_es_string).unwrap_or_default(),
        roles: Vec::new(),
        full_name: k.get("owner_full_name").cloned().unwrap_or(Value::Null),
        email: k.get("owner_email").cloned().unwrap_or(Value::Null),
        metadata: k.get("owner_metadata").cloned().unwrap_or_else(Value::object),
        realm_name: std::borrow::Cow::Borrowed("_es_api_key"),
        realm_type: "_es_api_key",
        authenticating: None,
        mapped_from: None,
        kind: AuthKind::ApiKey(Box::new(super::ApiKeyAuth {
            id: id.to_string(),
            name: k.get("name").cloned().unwrap_or(Value::Null),
            role_descriptors: k.get("role_descriptors").cloned().unwrap_or_else(Value::object),
            limited_by: k.get("limited_by").cloned().unwrap_or_else(Value::object),
            cross_cluster: k.get("type").and_then(Value::as_str) == Some("cross_cluster"),
            remote: None,
            derived: None,
            makers: k.get(MAKERS).and_then(Value::as_array).cloned().unwrap_or_default(),
        })),
    }
}

/// Authenticates a linked remote cluster's request ([`crate::remote::links`]): a
/// `cross_cluster` key of this cluster (never a REST key), valid and not expired, with the
/// role descriptor sets of the user it was sent for (`access`, the
/// [`crate::remote::links::REMOTE_ACCESS_HEADER`]), which limit the key's access.
pub fn authenticate_link(cluster: &Cluster, value: &str, access: &str) -> EsResult<Principal> {
    let decoded = super::b64_decode(value).map_err(|e| super::unauthorized_credentials(format!("API key: {e}")))?;
    let text = String::from_utf8_lossy(&decoded).into_owned();
    let Some((id, secret)) = text.split_once(':').filter(|(i, s)| !i.is_empty() && !s.is_empty()) else {
        return Err(super::unauthorized_credentials("API key: invalid ApiKey value"));
    };
    let refused = || super::unauthorized_credentials(format!("API key: unable to authenticate cross-cluster API key [{id}]"));
    // `<id>@<cluster>` names the cluster for the node: this one, or it's no key of this cluster's.
    let Some(id) = presented_id(cluster, id) else { return Err(refused()) };
    let st = cluster.state();
    let Some(k) = st.metadata.xpack.get(KEYS, id) else { return Err(refused()) };
    if k.get("invalidated").and_then(Value::as_bool) == Some(true)
        || k.get("expiration").and_then(Value::as_i64).is_some_and(|exp| exp <= crate::time::now_millis())
        || maker_problem(st.metadata.xpack.family(KEYS), k, crate::time::now_millis()).is_some()
        || !super::verify_secret(secret, k.get("hash").and_then(Value::as_str).unwrap_or_default())
    {
        return Err(refused());
    }
    if let Some(ty) = k.get("type").and_then(Value::as_str).filter(|t| *t != "cross_cluster") {
        return Err(super::unauthorized(format!("authentication expected API key type of [cross_cluster], but API key [{id}] has type [{ty}]")));
    }
    if access.len() > crate::remote::links::MAX_REMOTE_ACCESS {
        return Err(EsError::illegal_argument("remote access header too large"));
    }
    let access = crate::json::parse(access.as_bytes()).ok().flatten().unwrap_or(Value::Null);
    let roles = access.get("roles").and_then(Value::as_array).cloned().ok_or_else(|| EsError::illegal_argument("invalid remote access header"))?;
    let who = access.get("who").and_then(Value::as_str).unwrap_or("user []").to_string();
    let cluster = access.get("cluster").and_then(Value::as_str).unwrap_or_default();
    // A linking cluster that names no owner yet: its `who` is the best name it gave.
    let owner = format!("{cluster}/{}", access.get("owner").and_then(Value::as_str).unwrap_or(&who));
    Ok(Principal {
        username: k.get("username").map(Value::to_es_string).unwrap_or_default(),
        roles: Vec::new(),
        full_name: k.get("owner_full_name").cloned().unwrap_or(Value::Null),
        email: k.get("owner_email").cloned().unwrap_or(Value::Null),
        metadata: k.get("owner_metadata").cloned().unwrap_or_else(Value::object),
        realm_name: std::borrow::Cow::Borrowed("_es_api_key"),
        realm_type: "_es_api_key",
        authenticating: None,
        mapped_from: None,
        kind: AuthKind::ApiKey(Box::new(super::ApiKeyAuth {
            id: id.to_string(),
            name: k.get("name").cloned().unwrap_or(Value::Null),
            role_descriptors: k.get("role_descriptors").cloned().unwrap_or_else(Value::object),
            limited_by: Value::object(),
            cross_cluster: true,
            remote: Some(Box::new(super::RemoteUser { roles, who, owner })),
            derived: None,
            makers: k.get(MAKERS).and_then(Value::as_array).cloned().unwrap_or_default(),
        })),
    })
}

/// The owner's role descriptors (`limited_by`) for a key `p` creates.
fn limited_by(file: &super::FileRoles, st: &crate::meta::ClusterState, p: &Principal) -> Value {
    match &p.kind {
        // A key created with an API key is limited by that key's own limits.
        AuthKind::ApiKey(a) => a.limited_by.clone(),
        _ => {
            let mut m = Map::new();
            for r in &p.roles {
                if let Some(d) = super::resolve_role(file, st, r) {
                    m.insert(r.clone(), d);
                }
            }
            Value::Obj(m)
        }
    }
}

fn parse_descriptors(v: Option<&Value>) -> EsResult<Value> {
    let mut out = Map::new();
    if let Some(Value::Obj(m)) = v {
        for (name, d) in m {
            out.insert(name.clone(), super::users::parse_role(name, d, true)?);
        }
    }
    Ok(Value::Obj(out))
}

fn expiration_of(v: Option<&Value>, now: i64) -> EsResult<Option<i64>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(x) => Ok(Some(now + TimeValue::parse(&x.to_es_string(), "expiration")?.as_millis())),
    }
}

fn check_name(name: &Value) -> EsResult<()> {
    let s = name.as_str().unwrap_or_default();
    if s.is_empty() {
        return Err(EsError::action_request_validation(&["api key name is required".into()]));
    }
    if s.chars().count() > 256 {
        return Err(EsError::action_request_validation(&["api key name may not be more than 256 characters long".into()]));
    }
    if s != s.trim() {
        return Err(EsError::action_request_validation(&["api key name may not begin or end with whitespace".into()]));
    }
    if s.starts_with('_') {
        return Err(EsError::action_request_validation(&["api key name may not begin with an underscore".into()]));
    }
    Ok(())
}

struct NewKey {
    name: Value,
    expiration: Option<i64>,
    role_descriptors: Value,
    metadata: Value,
    cross_cluster: Option<Value>,
}

/// A key doc's field (roll's own) holding the realm of the person a key made by an API key acts
/// for (its `realm` is `_es_api_key`).
pub const PAYER_REALM: &str = "roll_payer_realm";

/// A key doc's field (roll's own) on a key an API key made: what limited each of its makers
/// beyond their owner's roles, as an array of role descriptor sets, oldest maker first
/// ([`makers_of`]). Always there on such a key, empty when no maker had a limit of its own;
/// a key made by a key before the field existed has none ([`settle_keys_made_by_keys`]).
pub const MAKERS: &str = "limited_by_makers";

/// A key doc's field (roll's own) on a key an API key made: the id of the key that made it
/// (and [`MADE_BY_DERIVED`], the derived key's own id, when a derived key did).
pub const MADE_BY: &str = "roll_made_by";
pub const MADE_BY_DERIVED: &str = "roll_made_by_derived";

/// What limits a key that `by` makes, beside its owner's roles ([`MAKERS`]): what limited
/// `by`'s own makers, then `by`'s own role descriptors, a linked request's role sets, and a
/// derived key's narrowing. Elasticsearch refuses a key that makes a key (400: "creating
/// derived api keys requires an explicit role descriptor that is empty"); roll makes it, as
/// its maker narrowed: without this a key held to a role query made itself one that read
/// every document (review 4 of #2796, H1).
pub(super) fn makers_of(by: &super::ApiKeyAuth) -> Vec<Value> {
    let some = |v: &Value| v.as_object().is_some_and(|m| !m.is_empty());
    let mut makers = by.makers.clone();
    makers.extend(Some(&by.role_descriptors).filter(|d| some(d)).cloned());
    makers.extend(by.remote.iter().flat_map(|r| r.roles.iter()).cloned());
    makers.extend(by.derived.iter().map(|d| d.narrowing.clone()));
    makers
}

/// Whether a key's role descriptors grant anything: there are none (the key is then its
/// owner's whole), or one holds a privilege of any kind.
fn grants_any_privileges(descriptors: &Value) -> bool {
    let empty = |v: &Value| match v {
        Value::Null => true,
        Value::Arr(a) => a.is_empty(),
        Value::Obj(m) => m.is_empty(),
        _ => false,
    };
    let grants = |d: &Value| d.as_object().is_none_or(|m| m.iter().any(|(k, v)| !matches!(k.as_str(), "metadata" | "transient_metadata" | "description") && !empty(v)));
    descriptors.as_object().is_none_or(|m| m.is_empty() || m.values().any(grants))
}

/// What [`settle_keys_made_by_keys`] or [`resettle_keys_made_by_keys`] did: the ids of the
/// keys it gave their makers' limits, and of those it invalidated.
#[derive(Debug, Default, PartialEq)]
pub struct Settled {
    pub rebuilt: Vec<String>,
    pub invalidated: Vec<String>,
}

/// Gives the keys that API keys made before [`MAKERS`] existed their makers' limits, when a
/// cluster is loaded: live keys whose realm reads `_es_api_key` and that have no such field.
/// They were limited by their owner's roles alone. Their records don't say which key made
/// them, and key records are never removed, so the possible makers of one are all on
/// record: the same person's other keys (the same user, of the same realm). **Not by when
/// each was made**: `creation` is the clock of the node that took the request, and a
/// cluster moves between nodes, so a maker can read later than what it made. A key gets
///
/// - no limit, when its own descriptors grant nothing, or no other key of its person has a
///   limit to pass on (a key with makers' limits on record, or descriptors of its own; for
///   another key still to settle, its descriptors): nothing that made it had one;
/// - its one possible maker's limits, when its person has exactly one other key and that
///   one's limits are on record ([`MADE_BY`] is set too);
///
/// and is **invalidated** otherwise: several other keys of which one had limits (which one
/// made it isn't known), none on record, or a key from before [`PAYER_REALM`] (whose keys
/// its person's are isn't known either).
pub async fn settle_keys_made_by_keys(cluster: &Cluster) -> EsResult<Settled> {
    if settlements(&cluster.state(), false).is_empty() {
        return Ok(Settled::default());
    }
    let now = crate::time::now_millis();
    cluster.update(move |st| Ok(settle(st, settlements(st, false), now))).await
}

/// The cluster's note that [`resettle_keys_made_by_keys`] ran: an x-pack family and a name
/// in it (the family of the invariant's own notes, which no caller writes).
pub const RESETTLED: (&str, &str) = (super::invariant::SEED.0, "keys_resettled");

/// Settles once more, by the rule above, the keys an earlier settlement left with no limit:
/// live keys whose realm reads `_es_api_key`, with an empty [`MAKERS`] and no [`MADE_BY`].
/// That settlement took a key's possible makers to be its person's keys made no later, by
/// their records' `creation`, so a key whose narrowed maker's node ran behind was left
/// unlimited. Once per cluster ([`RESETTLED`]): a key this leaves as it is stays so, whatever
/// keys its person makes after.
pub async fn resettle_keys_made_by_keys(cluster: &Cluster) -> EsResult<Settled> {
    let ran = |st: &crate::meta::ClusterState| st.metadata.xpack.get(RESETTLED.0, RESETTLED.1).is_some();
    if ran(&cluster.state()) {
        return Ok(Settled::default());
    }
    let now = crate::time::now_millis();
    cluster
        .update(move |st| {
            if ran(st) {
                return Ok(Settled::default());
            }
            let done = settle(st, settlements(st, true), now);
            store::family_mut(st, RESETTLED.0).insert(RESETTLED.1.to_string(), obj! { "at" => now, "rebuilt" => done.rebuilt.len() as i64, "invalidated" => done.invalidated.len() as i64 });
            Ok(done)
        })
        .await
}

/// A settled key's makers' limits, and its maker's id where one key made it.
type Limits = (Vec<Value>, Option<String>);

/// What to write on each key of `st` to settle: its [`Limits`], or `None` to invalidate it.
/// The keys to settle are the ones with no [`MAKERS`]; with `again`, the ones an earlier
/// settlement left with no limit, less those this one leaves so too.
fn settlements(st: &crate::meta::ClusterState, again: bool) -> Vec<(String, Option<Limits>)> {
    let text = |k: &Value, f: &str| k.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
    let made_by_key = |k: &Value| k.get("realm").and_then(Value::as_str) == Some("_es_api_key");
    let unsettled = |k: &Value| {
        made_by_key(k)
            && k.get("invalidated").and_then(Value::as_bool) != Some(true)
            && match k.get(MAKERS) {
                None => !again,
                Some(makers) => again && makers.as_array().is_some_and(|m| m.is_empty()) && k.get(MADE_BY).is_none(),
            }
    };
    // The person a key acts for: its own realm, or the one carried from its maker.
    let person = |k: &Value| (text(k, "username"), k.get(PAYER_REALM).or_else(|| k.get("realm")).and_then(Value::as_str).unwrap_or_default().to_string());
    let keys: Vec<(&String, &Value)> = st.metadata.xpack.iter(KEYS).collect();
    let own = |k: &Value| Some(k.get("role_descriptors").cloned().unwrap_or(Value::Null)).filter(|d| d.as_object().is_some_and(|m| !m.is_empty()));
    // What a key passes on to a key it makes: its makers' limits, then its own
    // descriptors. `None` for a key made by a key with no limits on record: what it
    // carried isn't known, only what it would add.
    let passes_on = |k: &Value| -> Option<Vec<Value>> {
        let mut carried = match (made_by_key(k), k.get(MAKERS).and_then(Value::as_array)) {
            (false, _) => Vec::new(),
            (true, Some(makers)) => makers.clone(),
            (true, None) => return None,
        };
        carried.extend(own(k));
        Some(carried)
    };
    let mut out = Vec::new();
    for (id, k) in keys.iter().filter(|(_, k)| unsettled(k)) {
        // A key older than `PAYER_REALM`, or made in such a key's line: its person's
        // realm isn't on record, so neither are its person's other keys.
        let whose = Some(person(k)).filter(|(_, realm)| realm != "_es_api_key");
        let others: Vec<&(&String, &Value)> = keys.iter().filter(|(mid, m)| mid != id && whose.as_ref() == Some(&person(m))).collect();
        // Nothing among its person's keys has a limit: whichever made it had none, and
        // so had whichever made that one.
        let nothing_to_pass = !others.is_empty() && others.iter().all(|(_, m)| passes_on(m).map_or_else(|| own(m).is_none(), |l| l.is_empty()));
        let settled = if !grants_any_privileges(k.get("role_descriptors").unwrap_or(&Value::Null)) || nothing_to_pass {
            Some((Vec::new(), None))
        } else if let [one] = others.as_slice() {
            passes_on(one.1).map(|l| (l, Some(one.0.clone())))
        } else {
            None
        };
        // Settled again and still with no limit: nothing to write.
        if again && matches!(&settled, Some((limits, None)) if limits.is_empty()) {
            continue;
        }
        out.push(((*id).clone(), settled));
    }
    out
}

/// Writes [`settlements`] on the keys of `st`.
fn settle(st: &mut crate::meta::ClusterState, todo: Vec<(String, Option<Limits>)>, now: i64) -> Settled {
    let keys = store::family_mut(st, KEYS);
    let mut done = Settled::default();
    for (id, settled) in todo {
        let Some(Value::Obj(m)) = keys.get_mut(&id) else { continue };
        match settled {
            Some((makers, by)) => {
                m.insert(MAKERS.into(), Value::Arr(makers));
                if let Some(by) = by {
                    m.insert(MADE_BY.into(), by.into());
                }
                done.rebuilt.push(id);
            }
            None => {
                m.insert("invalidated".into(), true.into());
                m.insert("invalidation".into(), now.into());
                done.invalidated.push(id);
            }
        }
    }
    done
}

async fn store_key(ctx: &Ctx<'_>, owner: &Principal, k: NewKey) -> EsResult<Reply> {
    let id = crate::meta::names::time_based_id();
    let secret = super::random_b64url(16);
    let st = ctx.state();
    let limited = if k.cross_cluster.is_some() { Value::object() } else { limited_by(&super::file_roles(ctx.cluster), &st, owner) };
    let (realm, realm_type) = match &owner.kind {
        AuthKind::ApiKey(_) => ("_es_api_key", "_es_api_key"),
        _ => (&*owner.realm_name, owner.realm_type),
    };
    let mut doc = Map::new();
    doc.insert("id".into(), id.clone().into());
    doc.insert("name".into(), k.name.clone());
    doc.insert("type".into(), (if k.cross_cluster.is_some() { "cross_cluster" } else { "rest" }).into());
    doc.insert("creation".into(), ctx.now_ms.into());
    if let Some(e) = k.expiration {
        doc.insert("expiration".into(), e.into());
    }
    doc.insert("invalidated".into(), false.into());
    doc.insert("username".into(), owner.username.clone().into());
    doc.insert("realm".into(), realm.into());
    doc.insert("realm_type".into(), realm_type.into());
    // A key an API key made records `_es_api_key` as its realm, as Elasticsearch does; the realm
    // of the person it acts for is kept beside it (never printed: `key_view` lists its fields),
    // so what is counted per person (chat's budgets) counts it as theirs.
    if let AuthKind::ApiKey(by) = &owner.kind
        && let Some(maker) = st.metadata.xpack.get(KEYS, &by.id)
        && let Some(r) = maker.get(PAYER_REALM).or_else(|| maker.get("realm")).and_then(Value::as_str)
    {
        doc.insert(PAYER_REALM.into(), r.into());
    }
    // And it is limited as its maker is, with its maker on record.
    if let AuthKind::ApiKey(by) = &owner.kind {
        doc.insert(MAKERS.into(), Value::Arr(makers_of(by)));
        doc.insert(MADE_BY.into(), by.id.clone().into());
        if let Some(d) = &by.derived {
            doc.insert(MADE_BY_DERIVED.into(), d.id.clone().into());
        }
    }
    // A new key's `derive` is checked as an update from nothing: its first generation only.
    let mut metadata = k.metadata;
    super::derived::on_update(&mut metadata, &Value::Null)?;
    doc.insert("metadata".into(), metadata);
    doc.insert("role_descriptors".into(), k.role_descriptors);
    doc.insert("limited_by".into(), limited);
    if let Some(a) = k.cross_cluster {
        doc.insert("access".into(), a);
    }
    doc.insert("owner_metadata".into(), owner.metadata.clone());
    doc.insert("owner_full_name".into(), owner.full_name.clone());
    doc.insert("owner_email".into(), owner.email.clone());
    doc.insert("hash".into(), super::hash_secret(&secret).into());
    let now = ctx.now_ms;
    let key_id = id.clone();
    ctx.cluster.update(move |st| store::put(st, KEYS, &key_id, Value::Obj(doc), now)).await?;
    use base64::Engine;
    // At the cluster's own address, Elasticsearch's `<id>:<secret>`, which works there. Anywhere
    // else (a shared address, roll's console), `<id>@<cluster>:<secret>`: roll's nodes route it
    // to this cluster at any address, and only this cluster accepts it ([`presented_id`]), so a
    // copied value works wherever roll hands the cluster out. `id` and `api_key` stay
    // Elasticsearch's.
    let encoded = match ctx.request.own_address {
        true => base64::engine::general_purpose::STANDARD.encode(format!("{id}:{secret}")),
        false => base64::engine::general_purpose::STANDARD.encode(format!("{id}@{}:{secret}", ctx.cluster.name)),
    };
    let mut out = Map::new();
    out.insert("id".into(), id.into());
    out.insert("name".into(), k.name);
    if let Some(e) = k.expiration {
        out.insert("expiration".into(), e.into());
    }
    out.insert("api_key".into(), secret.into());
    out.insert("encoded".into(), encoded.into());
    Reply::ok(Value::Obj(out))
}

/// `CreateApiKeyRequestBuilder.PARSER` (`api_key_request`): its parse errors, then the
/// request validation.
fn parse_create(ctx: &Ctx, body: &Value) -> EsResult<NewKey> {
    use crate::json::locate::{Seg, Target, locate};
    const PARSER: &str = "api_key_request";
    if let Some(m) = body.as_object()
        && let Some(k) = m.keys().find(|k| !matches!(k.as_str(), "name" | "expiration" | "role_descriptors" | "metadata"))
    {
        return Err(crate::xpack::unknown_field(ctx, PARSER, k));
    }
    let name = match body.get("name") {
        None => return Err(EsError::illegal_argument("Required [name]")),
        Some(Value::Null) => {
            let (l, c) = crate::xpack::value_loc(ctx, "name");
            return Err(EsError::x_content_parse(l, c, format!("[{PARSER}] name doesn't support values of type: VALUE_NULL")));
        }
        Some(n) => n.clone(),
    };
    let expiration = expiration_of(body.get("expiration"), ctx.now_ms)
        .map_err(|e| EsError::x_content_parse_bare(format!("Failed to build [{PARSER}] after last required field arrived")).caused_by(e))?;
    let role_descriptors = match body.get("role_descriptors") {
        Some(Value::Arr(_)) => {
            let (l, c) = crate::xpack::value_loc(ctx, "role_descriptors");
            return Err(EsError::x_content_parse(l, c, format!("[{PARSER}] failed to parse field [role_descriptors]"))
                .caused_by(EsError::illegal_argument("[role_descriptors] doesn't support arrays. Use a single object with multiple fields.")));
        }
        Some(Value::Obj(m)) => {
            let mut out = Map::new();
            for (rname, d) in m {
                match super::users::parse_role(rname, d, true) {
                    Ok(r) => {
                        out.insert(rname.clone(), r);
                    }
                    Err(e) => {
                        // Where the role parser stood: the offending field's value.
                        let bad = e.reason().rsplit_once("unexpected field [").map(|(_, f)| f.trim_end_matches(']').to_string());
                        let (l, c) = ctx
                            .raw_json()
                            .and_then(|src| match &bad {
                                Some(f) => locate(src, &[Seg::Key("role_descriptors"), Seg::Key(rname), Seg::Key(f)], Target::Value),
                                None => locate(src, &[Seg::Key("role_descriptors"), Seg::Key(rname)], Target::Value),
                            })
                            .unwrap_or((1, 1));
                        return Err(EsError::x_content_parse(l, c, format!("[{PARSER}] failed to parse field [role_descriptors]"))
                            .caused_by(EsError::x_content_parse(l, c, format!("[role_descriptors] failed to parse field [{rname}]")).caused_by(e)));
                    }
                }
            }
            Value::Obj(out)
        }
        _ => Value::object(),
    };
    let metadata = body.get("metadata").cloned().unwrap_or_else(Value::object);
    let mut errors: Vec<String> = Vec::new();
    if let Err(e) = check_name(&name) {
        errors.push(e.reason().trim_start_matches("Validation Failed: 1: ").trim_end_matches(';').to_string());
    }
    if metadata.as_object().is_some_and(|m| m.keys().any(|k| k.starts_with('_'))) {
        errors.push("API key metadata keys may not start with [_]".into());
    }
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    Ok(NewKey { name, expiration, role_descriptors, metadata, cross_cluster: None })
}

pub async fn create(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let k = parse_create(ctx, &body)?;
    let owner = super::principal(ctx).clone();
    store_key(ctx, &owner, k).await
}

/// `access` of a cross-cluster key as Elasticsearch keeps it (`CrossClusterApiKeyRoleDescriptorBuilder`):
/// the normalized access, and the role descriptor it grants: search reads (with their document
/// and field level security) under `cross_cluster_search` and `monitor_enrich`, replication
/// under `cross_cluster_replication`.
fn cross_cluster_descriptor(access: &Value) -> EsResult<(Value, Value)> {
    let Some(m) = access.as_object() else { return Err(EsError::illegal_argument("must specify non-empty access for either [search] or [replication]")) };
    let (mut cluster, mut indices, mut out) = (Vec::new(), Vec::new(), Map::new());
    let entries = |k: &str| m.get(k).and_then(Value::as_array).filter(|a| !a.is_empty());
    let (search, replication) = (entries("search"), entries("replication"));
    if let Some(s) = search {
        if replication.is_some() && s.iter().any(|e| e.get("query").is_some() || e.get("field_security").is_some()) {
            return Err(EsError::new(400, "x_content_parse_exception", "Failed to build [cross_cluster_api_key_request] after last required field arrived")
                .caused_by(EsError::illegal_argument("search does not support document or field level security if replication is assigned")));
        }
        cluster.extend([Value::from("cross_cluster_search"), Value::from("monitor_enrich")]);
        let mut shown = Vec::new();
        for e in s {
            let mut a = Map::new();
            a.insert("names".into(), e.get("names").cloned().unwrap_or_else(|| Value::Arr(Vec::new())));
            if let Some(fs) = e.get("field_security") {
                a.insert("field_security".into(), fs.clone());
            }
            if let Some(q) = e.get("query") {
                a.insert("query".into(), Value::from(q.as_str().map(str::to_string).unwrap_or_else(|| q.to_json())));
            }
            a.insert("allow_restricted_indices".into(), e.get("allow_restricted_indices").and_then(Value::as_bool).unwrap_or(false).into());
            let mut g = a.clone();
            g.shift_insert(1, "privileges".into(), crate::arr!["read", "read_cross_cluster", "view_index_metadata"]);
            indices.push(Value::Obj(g));
            shown.push(Value::Obj(a));
        }
        out.insert("search".into(), Value::Arr(shown));
    }
    if let Some(r) = replication {
        cluster.push(Value::from("cross_cluster_replication"));
        let mut shown = Vec::new();
        for e in r {
            let names = e.get("names").cloned().unwrap_or_else(|| Value::Arr(Vec::new()));
            let restricted = e.get("allow_restricted_indices").and_then(Value::as_bool).unwrap_or(false);
            indices.push(obj! {
                "names" => names.clone(),
                "privileges" => crate::arr!["cross_cluster_replication", "cross_cluster_replication_internal"],
                "allow_restricted_indices" => restricted,
            });
            shown.push(obj! { "names" => names, "allow_restricted_indices" => restricted });
        }
        out.insert("replication".into(), Value::Arr(shown));
    }
    if cluster.is_empty() {
        return Err(EsError::illegal_argument("must specify non-empty access for either [search] or [replication]"));
    }
    let descriptor = obj! { "cross_cluster" => obj! {
        "cluster" => Value::Arr(cluster), "indices" => Value::Arr(indices), "applications" => Value::Arr(Vec::new()),
        "run_as" => Value::Arr(Vec::new()), "metadata" => obj! {}, "transient_metadata" => obj! { "enabled" => true },
    } };
    Ok((Value::Obj(out), descriptor))
}

pub async fn create_cross_cluster(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let name = body.get("name").cloned().unwrap_or(Value::Null);
    check_name(&name)?;
    let (access, role_descriptors) = cross_cluster_descriptor(body.get("access").unwrap_or(&Value::Null))?;
    let k = NewKey {
        name,
        expiration: expiration_of(body.get("expiration"), ctx.now_ms)?,
        role_descriptors,
        metadata: body.get("metadata").cloned().unwrap_or_else(Value::object),
        cross_cluster: Some(access),
    };
    let owner = super::principal(ctx).clone();
    store_key(ctx, &owner, k).await
}

pub async fn grant(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let grant_type = body.get("grant_type").and_then(Value::as_str);
    if body.get("client_authentication").is_some() && grant_type == Some("password") {
        return Err(EsError::action_request_validation(&["[client_authentication] is not supported for grant_type [password]".into()]));
    }
    let mut owner = super::tokens::grant_principal(ctx.cluster, &body, "cluster:admin/xpack/security/api_key/grant").await?;
    // Client authentication goes with JWTs, which roll doesn't issue: no access token of roll's
    // takes it.
    if body.get("client_authentication").is_some() {
        return Err(EsError::security(400, "[client_authentication] not supported with the supplied access_token type"));
    }
    // `run_as`: the key belongs to the user the granted credentials may run as.
    if let Some(target) = body.get("run_as").and_then(Value::as_str) {
        let st = ctx.state();
        let eff = super::effective(&super::file_roles(ctx.cluster), &st, &owner);
        match super::users::lookup_user(ctx.cluster, target).filter(|_| eff.allows_run_as(target)) {
            Some(u) => owner = u,
            None => return Err(super::run_as_denied(&owner, "cluster:admin/xpack/security/user/authenticate", target)),
        }
    }
    let key = body.get("api_key").cloned().unwrap_or_else(Value::object);
    let name = key.get("name").cloned().unwrap_or(Value::Null);
    check_name(&name)?;
    let k = NewKey {
        name,
        expiration: expiration_of(key.get("expiration"), ctx.now_ms)?,
        role_descriptors: parse_descriptors(key.get("role_descriptors"))?,
        metadata: key.get("metadata").cloned().unwrap_or_else(Value::object),
        cross_cluster: None,
    };
    store_key(ctx, &owner, k).await
}

/// Whether `manage_own_api_key` grants the request (`ManageOwnApiKeyClusterPrivilege`):
/// creating, querying and updating keys (their handlers act on the caller's own keys only),
/// and getting or invalidating keys the request shows to be the caller's own: `owner=true`,
/// or the caller's username with its realm; an API key only itself, by its id. Granting keys
/// and every other API key request need `manage_api_key`.
pub fn own_keys_request(ctx: &Ctx, p: &Principal) -> bool {
    let owns = |id: Option<&str>, username: Option<&str>, realm: Option<&str>, owner: bool| match &p.kind {
        AuthKind::ApiKey(a) => id == Some(a.id.as_str()),
        _ => owner || matches!((username, realm), (Some(u), Some(r)) if !u.is_empty() && !r.is_empty() && u == p.username && r == p.realm_name),
    };
    // A key sees its owner's role descriptors only with `manage_api_key`.
    if matches!(p.kind, AuthKind::ApiKey(_)) && ctx.bool_param("with_limited_by", false).unwrap_or(true) {
        return false;
    }
    match ctx.api.name() {
        "security.create_api_key" | "security.query_api_keys" | "security.update_api_key" | "security.bulk_update_api_keys" => true,
        "security.get_api_key" => owns(ctx.query("id"), ctx.query("username"), ctx.query("realm_name"), ctx.bool_param("owner", false).unwrap_or(false)),
        "security.invalidate_api_key" => {
            let Ok(body) = ctx.body() else { return false };
            let body = body.unwrap_or_else(Value::object);
            let text = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
            let (username, realm) = (text("username"), text("realm_name"));
            let owner = body.get("owner").and_then(Value::as_bool).unwrap_or(false);
            let mut ids: Vec<String> = body.get("ids").and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect()).unwrap_or_default();
            ids.extend(text("id"));
            if ids.is_empty() {
                owns(None, username.as_deref(), realm.as_deref(), owner)
            } else {
                ids.iter().all(|i| owns(Some(i), username.as_deref(), realm.as_deref(), owner))
            }
        }
        _ => false,
    }
}

/// Whether the principal may see and manage every key (`manage_api_key`), not only its own.
fn manages_all(ctx: &Ctx) -> bool {
    let p = super::principal(ctx);
    p.is_superuser() || super::effective(&super::file_roles(ctx.cluster), &ctx.state(), p).has_cluster_privilege("manage_api_key")
}

/// Whether `k` is the principal's own: a user's keys, or an API key itself (it owns no other).
fn owned_by(k: &Value, p: &Principal) -> bool {
    match &p.kind {
        AuthKind::ApiKey(a) => k.get("id").and_then(Value::as_str) == Some(a.id.as_str()),
        // A person's own: made by them, or by a key of theirs (its realm reads `_es_api_key`;
        // the person's is kept beside it, [`PAYER_REALM`]). So `owner=true` lists a key's
        // key, and its person invalidates it.
        _ => {
            let realm = match k.get("realm").and_then(Value::as_str) {
                Some("_es_api_key") => k.get(PAYER_REALM).and_then(Value::as_str),
                other => other,
            };
            k.get("username").and_then(Value::as_str) == Some(p.username.as_str()) && realm == Some(&*p.realm_name)
        }
    }
}

/// A key as the get and query APIs print it.
fn key_view(k: &Value, with_limited_by: bool, profile_uid: Option<Value>) -> Value {
    let redacted = super::derived::redacted(k);
    let k = redacted.as_ref().unwrap_or(k);
    let mut out = Map::new();
    for f in ["id", "name", "type", "creation", "expiration", "invalidated", "invalidation", "username", "realm", "realm_type", "metadata", "role_descriptors"] {
        if let Some(v) = k.get(f) {
            out.insert(f.into(), v.clone());
        }
    }
    if with_limited_by && k.get("type").and_then(Value::as_str) != Some("cross_cluster") {
        out.insert("limited_by".into(), Value::Arr(vec![k.get("limited_by").cloned().unwrap_or_else(Value::object)]));
    }
    if let Some(a) = k.get("access") {
        out.insert("access".into(), a.clone());
    }
    if let Some(u) = profile_uid {
        out.insert("profile_uid".into(), u);
    }
    Value::Obj(out)
}

pub fn get(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let p = super::principal(ctx);
    let all = manages_all(ctx);
    let owner = ctx.bool_param("owner", false)?;
    let active_only = ctx.bool_param("active_only", false)?;
    let with_limited_by = ctx.bool_param("with_limited_by", false)?;
    let id = ctx.query("id");
    let name = ctx.query("name");
    let username = ctx.query("username");
    let realm = ctx.query("realm_name");
    if (id.is_some() || name.is_some()) && (username.is_some() || realm.is_some()) && owner {
        return Err(EsError::action_request_validation(&["username or realm name must not be specified when the current user owner flag is set".into()]));
    }
    let mut keys = Vec::new();
    for (_, k) in st.metadata.xpack.iter(KEYS) {
        if (!all || owner) && !owned_by(k, p) {
            continue;
        }
        if id.is_some_and(|i| k.get("id").and_then(Value::as_str) != Some(i)) {
            continue;
        }
        if let Some(n) = name
            && !crate::xcontent::filter::glob_match(n, k.get("name").and_then(Value::as_str).unwrap_or_default())
        {
            continue;
        }
        if username.is_some_and(|u| k.get("username").and_then(Value::as_str) != Some(u)) || realm.is_some_and(|r| k.get("realm").and_then(Value::as_str) != Some(r)) {
            continue;
        }
        if active_only && (k.get("invalidated").and_then(Value::as_bool) == Some(true) || k.get("expiration").and_then(Value::as_i64).is_some_and(|e| e <= ctx.now_ms)) {
            continue;
        }
        keys.push((k.get("creation").and_then(Value::as_i64).unwrap_or(0), key_view(k, with_limited_by, None)));
    }
    keys.sort_by_key(|(c, _)| *c);
    if keys.is_empty() && (id.is_some() || name.is_some()) {
        return Err(EsError::resource_not_found(match (id, name) {
            (Some(i), _) => format!("api key with id [{i}] was not found"),
            (_, Some(n)) => format!("api key with name [{n}] was not found"),
            _ => "api key was not found".into(),
        }));
    }
    Reply::ok(obj! { "api_keys" => Value::Arr(keys.into_iter().map(|(_, v)| v).collect()) })
}

fn key_fields(k: &Value, f: &str) -> Vec<Value> {
    // Never a signing secret, even sealed: a query can't probe it.
    let redacted = super::derived::redacted(k);
    let k = redacted.as_ref().unwrap_or(k);
    match f {
        "id" | "_id" => query::path_values(k, "id"),
        "name" | "type" | "creation" | "expiration" | "invalidated" | "invalidation" | "username" => query::path_values(k, f),
        "realm_name" | "realm" => query::path_values(k, "realm"),
        _ if f.starts_with("metadata.") || f.starts_with("metadata_flattened") => query::path_values(k, &f.replacen("metadata_flattened", "metadata", 1)),
        "*" => query::path_values(k, "*"),
        _ => Vec::new(),
    }
}

pub fn query_keys(ctx: &Ctx) -> EsResult<Reply> {
    let body = ctx.body()?;
    let req = QueryRequest::parse(body.as_ref(), "query_api_key_request")?;
    let st = ctx.state();
    let p = super::principal(ctx);
    let all = manages_all(ctx);
    let with_limited_by = ctx.bool_param("with_limited_by", false)?;
    let objs: Vec<(String, Value)> = st.metadata.xpack.iter(KEYS).filter(|(_, k)| all || owned_by(k, p)).map(|(i, k)| (i.clone(), k.clone())).collect();
    let aggregations = req.aggs.as_ref().map(|a| query::aggregate(&req, a, &objs, &key_fields)).transpose()?;
    let (total, page) = query::run(&req, objs, &key_fields)?;
    let sorted = !req.sort.is_empty();
    let hits = page.into_iter().map(|(k, keys)| query::with_sort(key_view(&k, with_limited_by, None), keys, sorted)).collect();
    let mut out = query::response(total, "api_keys", hits);
    if let (Some(a), Value::Obj(m)) = (aggregations, &mut out) {
        m.insert("aggregations".into(), a);
    }
    Reply::ok(out)
}

pub async fn invalidate(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let mut ids: Vec<String> = match body.get("ids") {
        Some(Value::Arr(a)) => a.iter().map(Value::to_es_string).collect(),
        _ => Vec::new(),
    };
    if let Some(i) = body.get("id") {
        ids.push(i.to_es_string());
    }
    let name = body.get("name").map(Value::to_es_string);
    let username = body.get("username").map(Value::to_es_string);
    let realm = body.get("realm_name").map(Value::to_es_string);
    let owner = body.get("owner").and_then(Value::as_bool).unwrap_or(false);
    if ids.is_empty() && name.is_none() && username.is_none() && realm.is_none() && !owner {
        return Err(EsError::action_request_validation(&["One of [api key id(s), api key name, username, realm name] must be specified if [owner] flag is false".into()]));
    }
    let p = super::principal(ctx).clone();
    let all = manages_all(ctx) && !owner;
    let dormant = ctx.request.header(super::DORMANT_KEY_HEADER).is_some();
    let now = ctx.now_ms;
    let invalidated = ctx
        .cluster
        .update(move |st| {
            let mut out = Vec::new();
            // roll's revocation of OpenSearch keys from before a switch of flavor: their users.
            if dormant && all {
                use super::opensearch::{KEY_USER_PREFIXES, Kind};
                for id in ids.iter().filter(|id| KEY_USER_PREFIXES.iter().any(|p| id.starts_with(p))) {
                    if store::remove(st, Kind::Users.family(), id).is_some() {
                        store::remove(st, Kind::Roles.family(), id);
                        out.push(id.clone());
                    }
                }
                return Ok(out);
            }
            let candidates: Vec<(String, Value)> = st.metadata.xpack.iter(KEYS).map(|(i, k)| (i.clone(), k.clone())).collect();
            for (id, mut k) in candidates {
                if k.get("invalidated").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if !all && !owned_by(&k, &p) {
                    continue;
                }
                if !ids.is_empty() && !ids.contains(&id) {
                    continue;
                }
                if name.as_ref().is_some_and(|n| !crate::xcontent::filter::glob_match(n, k.get("name").and_then(Value::as_str).unwrap_or_default())) {
                    continue;
                }
                if username.as_ref().is_some_and(|u| k.get("username").and_then(Value::as_str) != Some(u.as_str()))
                    || realm.as_ref().is_some_and(|r| k.get("realm").and_then(Value::as_str) != Some(r.as_str()))
                {
                    continue;
                }
                if let Value::Obj(m) = &mut k {
                    m.insert("invalidated".into(), true.into());
                    m.insert("invalidation".into(), now.into());
                }
                store::put(st, KEYS, &id, k, now)?;
                out.push(id);
            }
            Ok(out)
        })
        .await?;
    Reply::ok(obj! {
        "invalidated_api_keys" => Value::Arr(invalidated.into_iter().map(Value::from).collect()),
        "previously_invalidated_api_keys" => Value::Arr(Vec::new()),
        "error_count" => 0,
    })
}

/// Invalidates key `id` (as `DELETE _security/api_key` does); `Ok(false)` when there's no live
/// key of that id.
pub(crate) fn invalidate_id(st: &mut crate::meta::ClusterState, id: &str, now: i64) -> EsResult<bool> {
    let Some(mut k) = st.metadata.xpack.get(KEYS, id).cloned() else { return Ok(false) };
    if k.get("invalidated").and_then(Value::as_bool) == Some(true) {
        return Ok(false);
    }
    if let Value::Obj(m) = &mut k {
        m.insert("invalidated".into(), true.into());
        m.insert("invalidation".into(), now.into());
    }
    store::put(st, KEYS, id, k, now)?;
    Ok(true)
}

/// Applies an update to one key; `Ok(true)` when it changed anything.
fn apply_update(st: &mut crate::meta::ClusterState, file: &super::FileRoles, id: &str, p: &Principal, upd: &Update, cross: bool, now: i64) -> EsResult<bool> {
    let not_found = || EsError::resource_not_found(format!("no API key owned by requesting user found for ID [{id}]"));
    let Some(mut k) = st.metadata.xpack.get(KEYS, id).cloned() else { return Err(not_found()) };
    if !owned_by(&k, p) || k.get("invalidated").and_then(Value::as_bool) == Some(true) {
        return Err(not_found());
    }
    let is_cross = k.get("type").and_then(Value::as_str) == Some("cross_cluster");
    if is_cross != cross {
        return Err(EsError::illegal_argument(if cross {
            "cannot update API key of type [rest] while expected type is [cross_cluster]"
        } else {
            "cannot update API key of type [cross_cluster] while expected type is [rest]"
        }));
    }
    let before = k.clone();
    let limited = if cross { Value::object() } else { limited_by(file, st, p) };
    if let Value::Obj(m) = &mut k {
        if let Some(rd) = &upd.role_descriptors {
            m.insert("role_descriptors".into(), rd.clone());
        }
        if let Some(a) = &upd.access {
            m.insert("access".into(), a.clone());
        }
        if let Some(md) = &upd.metadata {
            let mut md = md.clone();
            super::derived::on_update(&mut md, &before)?;
            m.insert("metadata".into(), md);
        }
        if let Some(e) = upd.expiration {
            m.insert("expiration".into(), e.into());
        }
        m.insert("limited_by".into(), limited);
    }
    if k == before {
        return Ok(false);
    }
    store::put(st, KEYS, id, k, now)?;
    Ok(true)
}

#[derive(Clone)]
struct Update {
    role_descriptors: Option<Value>,
    access: Option<Value>,
    metadata: Option<Value>,
    expiration: Option<i64>,
}

fn parse_update(body: &Value, now: i64, cross: bool) -> EsResult<Update> {
    let (access, role_descriptors) = match (body.get("access"), cross) {
        (Some(a), true) => {
            let (a, d) = cross_cluster_descriptor(a)?;
            (Some(a), Some(d))
        }
        (_, false) if body.get("role_descriptors").is_some() => (None, Some(parse_descriptors(body.get("role_descriptors"))?)),
        _ => (None, None),
    };
    Ok(Update {
        role_descriptors,
        access,
        metadata: body.get("metadata").cloned(),
        expiration: expiration_of(body.get("expiration"), now)?,
    })
}

/// Who updates keys: a user, never an API key (`TransportBaseUpdateApiKeyAction`).
fn updater(ctx: &Ctx) -> EsResult<Principal> {
    let p = super::principal(ctx);
    if matches!(p.kind, AuthKind::ApiKey(_)) {
        return Err(EsError::illegal_argument("authentication via API key not supported: only the owner user can update an API key"));
    }
    Ok(p.clone())
}

pub async fn update(ctx: &Ctx<'_>, cross: bool) -> EsResult<Reply> {
    let id = ctx.path_param("id").unwrap_or_default().to_string();
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let upd = parse_update(&body, ctx.now_ms, cross)?;
    let p = updater(ctx)?;
    let now = ctx.now_ms;
    let file = super::file_roles(ctx.cluster);
    let updated = ctx.cluster.update(move |st| apply_update(st, &file, &id, &p, &upd, cross, now)).await?;
    Reply::ok(obj! { "updated" => updated })
}

pub async fn bulk_update(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let ids: Vec<String> = body.get("ids").and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect()).unwrap_or_default();
    let upd = parse_update(&body, ctx.now_ms, false)?;
    let p = updater(ctx)?;
    let now = ctx.now_ms;
    let file = super::file_roles(ctx.cluster);
    let results = ctx
        .cluster
        .update(move |st| {
            Ok(ids
                .iter()
                .map(|id| (id.clone(), apply_update(st, &file, id, &p, &upd, false, now)))
                .collect::<Vec<_>>())
        })
        .await?;
    let (mut updated, mut noops, mut errors) = (Vec::new(), Vec::new(), Map::new());
    for (id, r) in results {
        match r {
            Ok(true) => updated.push(Value::from(id)),
            Ok(false) => noops.push(Value::from(id)),
            Err(e) => {
                errors.insert(id, obj! { "type" => e.kind.to_string(), "reason" => e.reason().to_string() });
            }
        }
    }
    let mut out = Map::new();
    out.insert("updated".into(), Value::Arr(updated));
    out.insert("noops".into(), Value::Arr(noops));
    if !errors.is_empty() {
        out.insert("errors".into(), obj! { "count" => errors.len(), "details" => Value::Obj(errors) });
    }
    Reply::ok(Value::Obj(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_cluster_access_becomes_a_role() {
        let (_, d) = cross_cluster_descriptor(&obj! { "search" => crate::arr![obj! { "names" => crate::arr!["logs*"] }] }).unwrap();
        assert_eq!(d.pointer(&["cross_cluster", "cluster"]), Some(&crate::arr!["cross_cluster_search", "monitor_enrich"]));
        assert!(cross_cluster_descriptor(&obj! {}).is_err());
    }

    /// A new key's `encoded` is Elasticsearch's at the cluster's own address and names the
    /// cluster anywhere else; the cluster takes the bare id and its own qualifier, not another's.
    #[tokio::test]
    async fn encoded_names_its_cluster_off_its_own_address_and_only_it_accepts_it() {
        use base64::Engine;
        let c = Cluster::open(crate::cluster::ClusterConfig::new("c"), std::sync::Arc::new(crate::cluster::MemoryStore::new())).await.unwrap();
        let make = |own_address: bool| {
            let mut req = crate::EsRequest::json("POST", "/_security/api_key", r#"{"name":"k"}"#.to_string());
            req.own_address = own_address;
            let c = &c;
            async move {
                let r = crate::rest::handle(c, req).await;
                let k = crate::json::parse(&r.body).ok().flatten().unwrap_or_default();
                (k.get("id").unwrap().to_es_string(), k.get("api_key").unwrap().to_es_string(), k.get("encoded").unwrap().to_es_string())
            }
        };
        let b64 = |s: String| base64::engine::general_purpose::STANDARD.encode(s);
        let (id, secret, encoded) = make(true).await;
        assert_eq!(encoded, b64(format!("{id}:{secret}")));
        let (id, secret, encoded) = make(false).await;
        assert_eq!(encoded, b64(format!("{id}@c:{secret}")));
        assert!(authenticate(&c, &encoded).is_ok());
        assert!(authenticate(&c, &b64(format!("{id}:{secret}"))).is_ok());
        assert!(authenticate(&c, &b64(format!("{id}@d:{secret}"))).is_err());
    }

    #[test]
    fn names_are_validated() {
        assert!(check_name(&Value::from("k")).is_ok());
        assert!(check_name(&Value::Null).is_err());
        assert!(check_name(&Value::from("_k")).is_err());
    }

    /// What limits a key an API key makes: its maker's makers' limits, then its maker's own
    /// descriptors, then a derived maker's narrowing. A maker with none of them adds nothing.
    #[test]
    fn a_keys_key_carries_everything_that_limited_its_maker() {
        let q = |s: &str| crate::json::parse(s.as_bytes()).unwrap().unwrap();
        let (earlier, own, narrowing) = (q(r#"{"e":{"cluster":["monitor"]}}"#), q(r#"{"r":{"indices":[{"names":["i"],"privileges":["read"],"query":"{\"term\":{\"t\":\"a\"}}"}]}}"#), q(r#"{"roll_derived":{"cluster":[],"indices":[{"names":["i"],"privileges":["read"]}]}}"#));
        let key = |descriptors: Value, makers: Vec<Value>, derived: Option<Value>| super::super::ApiKeyAuth {
            id: "k".into(),
            name: Value::Null,
            role_descriptors: descriptors,
            limited_by: Value::object(),
            cross_cluster: false,
            remote: None,
            derived: derived.map(|narrowing| Box::new(super::super::derived::DerivedAuth { id: "d".into(), narrowing, user: None, per_minute: None, origins: Vec::new(), exp: 0, generation: 0 })),
            makers,
        };
        assert!(makers_of(&key(Value::object(), Vec::new(), None)).is_empty(), "a key with no limit of its own");
        assert_eq!(makers_of(&key(own.clone(), Vec::new(), None)), std::slice::from_ref(&own), "its descriptors");
        assert_eq!(makers_of(&key(own.clone(), vec![earlier.clone()], Some(narrowing.clone()))), [earlier.clone(), own, narrowing.clone()], "its makers', its own, a derived key's narrowing");
        assert_eq!(makers_of(&key(Value::object(), vec![earlier.clone()], Some(narrowing.clone()))), [earlier, narrowing]);
    }
}
