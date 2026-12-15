//! A cluster's authentication realms beyond the native, file and reserved ones
//! (`PUT/GET/DELETE _roll/security/realm/{name}`). Elasticsearch reads them from node settings
//! (`xpack.security.authc.realms.<type>.<name>.*`, a file and a keystore per node); a roll
//! cluster has no node of its own, so it keeps them in its state, under the same names, with
//! each secret sealed ([`crate::seal`], bound to the cluster and the realm's setting). Being
//! security state they follow the cluster's security across branches
//! ([`super::adopt_current_security`]), where their sealed secrets don't open: a branch's realm
//! needs its secrets given again. docs/search/sso.md is the design.
//!
//! Managing realms takes `manage_security` (any user with it can already make a superuser), and
//! every change is a `security_config_change` audit entry without the secrets. Slice 1 has the
//! `jwt` type ([`super::jwt`]) on Elasticsearch-flavor clusters.

use super::jwt;
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xpack::store;

pub const REALMS: &str = "security.realm";
/// The most realms a cluster configures.
pub const MAX_REALMS: usize = 10;
/// What a secret reads as (Elasticsearch's redaction marker); given back on a `PUT`, the stored
/// secret is kept.
pub const REDACTED: &str = "::es_redacted::";
/// Realm names that are Elasticsearch's or roll's own. `api_key`, `link` and `user` are how an
/// owner of a scroll, a point in time or a stored result starts
/// (`crate::search::contexts::owner_of`, `super::resource_owner`): no realm is named so.
const RESERVED_NAMES: &[&str] = &[
    "reserved", "default_native", "default_file", "native", "file", "_es_api_key", "_service_account", "roll", "internal", "__attach", "__anonymous", "__fallback", "_es_api_key_service", "api_key",
    "link", "user",
];
/// Settings every realm has.
const COMMON: &[&str] = &["type", "order", "enabled"];
/// The most bytes a realm's settings take as JSON.
const MAX_BYTES: usize = 128 * 1024;

/// The sealed kind of a realm's secret setting, bound to the cluster.
pub fn secret_kind(cluster: &Cluster, realm: &str, setting: &str) -> String {
    crate::seal::bind(cluster, &format!("realm.{realm}.{setting}"))
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') && !n.starts_with('_') && !RESERVED_NAMES.contains(&n)
}

/// Nested objects as dotted names (`{"claims": {"principal": "sub"}}` is `claims.principal`), as
/// `elasticsearch.yml` reads either.
fn flatten(prefix: &str, v: &Map, out: &mut Map) {
    for (k, val) in v {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match val {
            Value::Obj(m) => flatten(&key, m, out),
            other => {
                out.insert(key, other.clone());
            }
        }
    }
}

/// The cluster's configured realms (`name`, stored record), by `order`.
pub fn configured(cluster: &Cluster) -> Vec<(String, Value)> {
    let st = cluster.state();
    let mut out: Vec<(String, Value)> = st.metadata.xpack.iter(REALMS).map(|(k, v)| (k.clone(), v.clone())).collect();
    out.sort_by_key(|(n, v)| (v.get("order").and_then(Value::as_i64).unwrap_or(0), n.clone()));
    out
}

/// A stored `jwt` realm as its config.
pub fn config(name: &str, rec: &Value) -> EsResult<jwt::Config> {
    let empty = Map::new();
    let settings = rec.get("settings").and_then(Value::as_object).unwrap_or(&empty);
    let secrets = rec.get("secrets").and_then(Value::as_object).unwrap_or(&empty);
    if rec.get("type").and_then(Value::as_str) != Some(jwt::TYPE) {
        return Err(EsError::illegal_argument(format!("realm [{name}] isn't a jwt realm")));
    }
    jwt::Config::parse(name, rec.get("order").and_then(Value::as_i64).unwrap_or(0), rec.get("enabled").and_then(Value::as_bool).unwrap_or(true), settings, secrets)
}

fn elasticsearch_only(cluster: &Cluster) -> EsResult<()> {
    if cluster.dialect != crate::cluster::Dialect::Elasticsearch {
        return Err(EsError::illegal_argument("realms are configured on Elasticsearch-flavor clusters; OpenSearch Security's authc domains are a later slice (docs/search/sso.md)"));
    }
    Ok(())
}

/// `PUT _roll/security/realm/{name}`.
pub async fn put(ctx: &Ctx<'_>) -> EsResult<Reply> {
    elasticsearch_only(ctx.cluster)?;
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    if !valid_name(&name) {
        return Err(EsError::illegal_argument(format!("realm name [{name}] must be 1 to 64 letters, digits, '_' or '-', not start with '_', and not be one of {}", RESERVED_NAMES.join(", "))));
    }
    if ctx.body.len() > MAX_BYTES {
        return Err(EsError::illegal_argument(format!("a realm's settings are at most {} KiB", MAX_BYTES / 1024)));
    }
    let body = ctx.body()?.unwrap_or_else(Value::object);
    let Some(given) = body.as_object() else { return Err(EsError::parse(format!("failed to parse realm [{name}]"))) };
    let mut flat = Map::new();
    flatten("", given, &mut flat);
    let ty = flat.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
    match ty.as_str() {
        jwt::TYPE => {}
        "oidc" | "saml" | "pki" | "kerberos" | "ldap" | "active_directory" => {
            return Err(EsError::illegal_argument(format!("realm type [{ty}] isn't supported yet: roll takes [jwt] (docs/search/sso.md)")));
        }
        "" => return Err(EsError::illegal_argument(format!("realm [{name}]: [type] is required"))),
        t => return Err(EsError::illegal_argument(format!("unknown realm type [{t}]"))),
    }
    let order = flat.get("order").and_then(Value::as_i64).ok_or_else(|| EsError::illegal_argument(format!("realm [{name}]: [order] is required (an integer)")))?;
    let enabled = match flat.get("enabled") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(|| EsError::illegal_argument(format!("realm [{name}]: [enabled] is true or false")))?,
    };
    let mut settings = Map::new();
    let mut given_secrets: Vec<(String, String)> = Vec::new();
    for (k, v) in &flat {
        if COMMON.contains(&k.as_str()) {
            continue;
        }
        if jwt::SECRETS.contains(&k.as_str()) {
            let Some(s) = v.as_str().filter(|s| !s.is_empty()) else { return Err(EsError::illegal_argument(format!("realm [{name}]: [{k}] is a string"))) };
            given_secrets.push((k.clone(), s.to_string()));
            continue;
        }
        if k == "authorization_realms" {
            return Err(EsError::illegal_argument(format!("realm [{name}]: [authorization_realms] (delegated authorization) isn't supported yet")));
        }
        if !jwt::SETTINGS.contains(&k.as_str()) && !k.starts_with(jwt::REQUIRED_PREFIX) {
            return Err(EsError::illegal_argument(format!("realm [{name}]: unknown setting [{k}]; a jwt realm takes {}, {}<claim> and {}", jwt::SETTINGS.join(", "), jwt::REQUIRED_PREFIX, jwt::SECRETS.join(", "))));
        }
        settings.insert(k.clone(), v.clone());
    }
    // Secrets: sealed as given, or the stored one kept where the redaction marker came back.
    let cluster = ctx.cluster;
    let stored = cluster.state().metadata.xpack.get(REALMS, &name).cloned();
    let mut secrets = Map::new();
    for (k, plain) in given_secrets {
        let sealed = if plain == REDACTED {
            stored.as_ref().and_then(|r| r.pointer(&["secrets", k.as_str()])).cloned().ok_or_else(|| EsError::illegal_argument(format!("realm [{name}]: [{k}] has no stored value to keep")))?
        } else {
            Value::from(crate::seal::seal_given(cluster, &secret_kind(cluster, &name, &k), &plain)?)
        };
        secrets.insert(k, sealed);
    }
    // Checked as authentication reads it: a realm that's stored works.
    let cfg = jwt::Config::parse(&name, order, enabled, &settings, &secrets)?;
    // The key-set URL as its fetch will take it: https and a public address, unless the node's
    // operator lets realms reach private ones (local development).
    if let jwt::Jwks::Url(url) = &cfg.jwks {
        let egress = crate::egress::Egress::of_cluster(cluster, jwt::ALLOW_PRIVATE);
        let u = reqwest::Url::parse(url).map_err(|_| EsError::illegal_argument(format!("realm [{name}]: [pkc_jwkset_path] isn't a URL")))?;
        if u.scheme() != "https" && !egress.allow_private() {
            return Err(EsError::illegal_argument(format!("realm [{name}]: [pkc_jwkset_path] must be an https URL")));
        }
        egress.check_url(&u).map_err(|e| EsError::illegal_argument(format!("realm [{name}]: [pkc_jwkset_path]: {e}")))?;
    }
    if let Some(sealed) = &cfg.hmac_key {
        let need = cfg.algs.iter().filter(|a| a.is_hmac()).map(|a| a.min_hmac_key()).max().unwrap_or(32);
        if crate::seal::open(cluster, &secret_kind(cluster, &name, "hmac_key"), sealed).is_ok_and(|k| k.len() < need) {
            return Err(EsError::illegal_argument(format!("realm [{name}]: [hmac_key] is at least {need} bytes for its HS algorithms (HS256: 32, HS384: 48, HS512: 64)")));
        }
    }
    let rec = obj! { "type" => ty, "order" => order, "enabled" => enabled, "settings" => Value::Obj(settings), "secrets" => Value::Obj(secrets) };
    let now = ctx.now_ms;
    let n = name.clone();
    let created = cluster
        .update(move |st| {
            let others: Vec<(String, Value)> = st.metadata.xpack.iter(REALMS).filter(|(k, _)| **k != n).map(|(k, v)| (k.clone(), v.clone())).collect();
            if others.len() >= MAX_REALMS {
                return Err(EsError::illegal_argument(format!("a cluster has at most {MAX_REALMS} realms")));
            }
            if let Some((other, _)) = others.iter().find(|(_, v)| v.get("order").and_then(Value::as_i64) == Some(order)) {
                return Err(EsError::illegal_argument(format!("realms [{other}] and [{n}] have the same order [{order}]: each realm needs its own")));
            }
            store::put(st, REALMS, &n, rec, now)
        })
        .await?;
    cluster.xpack.jwks.forget(&name);
    Reply::ok(obj! { "realm" => obj! { "created" => created } })
}

/// A stored realm as `GET` shows it: its settings, each secret as [`REDACTED`].
fn shown(rec: &Value) -> Value {
    let mut m = Map::new();
    for k in COMMON {
        if let Some(v) = rec.get(k) {
            m.insert((*k).into(), v.clone());
        }
    }
    if let Some(Value::Obj(s)) = rec.get("settings") {
        m.extend(s.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    if let Some(Value::Obj(s)) = rec.get("secrets") {
        m.extend(s.keys().map(|k| (k.clone(), Value::from(REDACTED))));
    }
    Value::Obj(m)
}

/// `GET _roll/security/realm[/{name}]`.
pub fn get(ctx: &Ctx) -> EsResult<Reply> {
    elasticsearch_only(ctx.cluster)?;
    let mut out = Map::new();
    let all = configured(ctx.cluster);
    match ctx.list_param("name") {
        Some(names) if !names.is_empty() => {
            for (n, rec) in all.iter().filter(|(n, _)| names.contains(n)) {
                out.insert(n.clone(), shown(rec));
            }
            if out.is_empty() {
                return Ok(Reply::Body(404, Value::Obj(out)));
            }
        }
        _ => out.extend(all.iter().map(|(n, rec)| (n.clone(), shown(rec)))),
    }
    Reply::ok(Value::Obj(out))
}

/// `DELETE _roll/security/realm/{name}`.
pub async fn delete(ctx: &Ctx<'_>) -> EsResult<Reply> {
    elasticsearch_only(ctx.cluster)?;
    let name = ctx.path_param("name").unwrap_or_default().to_string();
    let n = name.clone();
    let found = ctx.cluster.update(move |st| Ok(store::remove(st, REALMS, &n).is_some())).await?;
    ctx.cluster.xpack.jwks.forget(&name);
    Ok(Reply::Body(if found { 200 } else { 404 }, obj! { "found" => found }))
}

/// A realm change's audit fields: its settings by name, whether each secret was given, never one.
pub fn audited(name: &str, body: &Value) -> Value {
    let mut flat = Map::new();
    if let Some(m) = body.as_object() {
        flatten("", m, &mut flat);
    }
    let mut m = Map::new();
    m.insert("name".into(), name.into());
    for (k, v) in flat {
        if jwt::SECRETS.contains(&k.as_str()) {
            m.insert(format!("has_{}", k.replace('.', "_")), true.into());
        } else {
            m.insert(k, v);
        }
    }
    Value::Obj(m)
}
