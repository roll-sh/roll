//! roll secrets in a read region (docs/secrets/multi-region.md): where each route is answered,
//! and the home's beacon.
//!
//! Metadata is served from the replica (`Local`). Reads of values (reveals, a version's value,
//! `…/values` and its exports, `…/values/delta`, `…/resolve`, TOTP codes) are too (`Values`, phase
//! 2): audited through the region's spool before they answer (audit.rs), and only while the
//! replica is within [`roll_region::VALUES_MAX_STALE`] of the home. One that would read a live
//! link or issue a dynamic credential goes home as it came (the design's `LocalOrHome`), and so
//! does any on a node with no spool. Everything else is forwarded: digests, logins, anything that
//! issues by its nature, every write. [`ROUTES`] names every route of [`crate::router`] once; a
//! test fails on a route without a row, or a row without a route. A path no row matches is
//! forwarded.
//!
//! Local reads are decided on the replica: its grants, sessions and memberships as of its lag.
//! No ledger yet (phase 3), so a revocation reaches a read region with the replica: metadata
//! within [`roll_region::MAX_STALE`] while the home is alive, values within
//! [`roll_region::VALUES_MAX_STALE`] (plus a beat and an ask), not the design's 10 s bound in
//! every case (docs/secrets.md, "In several regions").

use crate::{Result, Secrets};
use axum::http::Method;
use roll_region::Served::{self, Home, Local, Values};

/// The beacon (4.1): one row, its `seq` bumped every second by the home's `secrets:beacon`
/// singleton. A replica's row says how far it has replayed, read the same way on any Postgres.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS region_beacon (id INTEGER PRIMARY KEY, seq INTEGER NOT NULL, at INTEGER NOT NULL);";

impl Secrets {
    /// Whether this node's store is a read-only replica (a read region).
    pub fn read_only(&self) -> bool {
        self.db.is_read_only()
    }

    /// The beacon's `seq` as this node's database has it (0 before the first beat).
    pub fn beacon(&self) -> Result<u64> {
        let seq = self.db.read(|c| c.query_row("SELECT seq FROM region_beacon WHERE id = 1", (), |r| r.get::<_, i64>(0)).optional())?;
        Ok(seq.unwrap_or(0).max(0) as u64)
    }

    /// One beat at the home: the beacon's `seq` plus one, committed. Only the `secrets:beacon`
    /// singleton calls it, and only with regions configured: answers read [`Secrets::beacon`]
    /// (`roll_region::stamp`), never beat it.
    pub fn beacon_beat(&self) -> Result<u64> {
        let now = self.db.now_ms()?;
        let seq = self.db.write(|c| {
            c.execute("INSERT INTO region_beacon (id, seq, at) VALUES (1, 1, ?) ON CONFLICT (id) DO UPDATE SET seq = region_beacon.seq + 1, at = excluded.at", [now])?;
            c.query_row("SELECT seq FROM region_beacon WHERE id = 1", (), |r| r.get::<_, i64>(0))
        })?;
        Ok(seq.max(0) as u64)
    }
}

use code_sql::OptionalExtension;

/// roll secrets' product name in a read region's spool keys (`secrets/spool/<region>/<node>/<batch>`):
/// its reads' audit rows and last reads (audit.rs), merged by the home.
pub const SPOOL_PRODUCT: &str = "secrets";

/// Where a request to roll secrets is answered in a read region: its row's, or the home's.
pub fn served(method: &Method, path: &str) -> Served {
    let mut best: Option<(usize, Served)> = None;
    for (m, pattern, served) in ROUTES {
        if *m != method.as_str() {
            continue;
        }
        let Some(literal) = matches(pattern, path) else { continue };
        best = match best {
            // The most specific pattern wins (axum's static segments over parameters); a tie
            // forwards.
            Some((l, s)) if l > literal || (l == literal && s == Home) => Some((l, s)),
            _ => Some((literal, *served)),
        };
    }
    best.map_or(Home, |(_, s)| s)
}

/// What the home's answer to a request of roll secrets carries ([`roll_region::stamp`]): a write's,
/// the `seq` of the beacon's next beat after it (`X-Roll-Seq`), so the caller's next reads in a
/// read region wait for what it wrote; a read's, the `seq` the beacon is at. Every request is a
/// write but a read: a `GET` or `HEAD`, a route a read region answers itself, or a `POST` that
/// changes nothing a caller reads back ([`POSTED_READS`]).
pub fn stamp(method: &Method, path: &str) -> roll_region::Stamp {
    let read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) || served(method, path) != Home || (*method == Method::POST && POSTED_READS.iter().any(|p| matches(p, path).is_some()));
    if read { roll_region::Stamp::Read } else { roll_region::Stamp::Write }
}

/// `POST` routes that change nothing a caller reads back: their callers' next reads in a read
/// region don't wait on the next beat (transit's are called often).
const POSTED_READS: &[&str] = &[
    "/v1/secrets/ocsp/{id}",
    "/v1/secrets/projects/{project}/backup/verify",
    "/v1/secrets/projects/{project}/environments/{env}/diff",
    "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp/verify",
    "/v1/secrets/projects/{project}/syncs/preview",
    "/v1/secrets/projects/{project}/transit/{name}/datakey",
    "/v1/secrets/projects/{project}/transit/{name}/decrypt",
    "/v1/secrets/projects/{project}/transit/{name}/encrypt",
    "/v1/secrets/projects/{project}/transit/{name}/hmac",
    "/v1/secrets/projects/{project}/transit/{name}/hmac/verify",
    "/v1/secrets/projects/{project}/transit/{name}/rewrap",
    "/v1/secrets/projects/{project}/transit/{name}/sign",
    "/v1/secrets/projects/{project}/transit/{name}/verify",
    "/v1/secrets/projects/{project}/validity",
];

/// How many literal segments of `pattern` matched `path`, if it matches.
fn matches(pattern: &str, path: &str) -> Option<usize> {
    let mut want = pattern.split('/');
    let mut got = path.split('/');
    let mut literal = 0;
    loop {
        match (want.next(), got.next()) {
            (None, None) => return Some(literal),
            (Some(w), Some(g)) if w.starts_with("{*") => return (!g.is_empty()).then_some(literal),
            (Some(w), Some(g)) if w.starts_with('{') => {
                if g.is_empty() {
                    return None;
                }
            }
            (Some(w), Some(g)) if w == g => literal += 1,
            _ => return None,
        }
    }
}

/// Every route of [`crate::router`], as (method, pattern, where a read region answers it).
/// `Local` only for reads of names and metadata that don't reveal, resolve, issue, read a live
/// link or write; `Values` for reads of values that are audited and need nothing but the replica
/// (they go home by themselves when they'd issue or read a live link). Everything else is `Home`.
pub const ROUTES: &[(&str, &str, Served)] = &[
    ("DELETE", "/v1/secrets/projects/{project}/atlas-projects/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/audit/sinks/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/aws-roles/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/aws-users/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/backup/schedule", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cas/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cas/{id}/acme/eab/{eab}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cas/{id}/est/bindings/{binding}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cas/{id}/est/proxies/{proxy}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cas/{id}/scep/bindings/{binding}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/cloud-accounts/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/directories/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}/folders", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}/reach/cut-off", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/hosts", Home),
    ("DELETE", "/v1/secrets/projects/{project}/gateways/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/github-apps/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/identities/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/identities/{id}/machines/{chain}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/kms", Home),
    ("DELETE", "/v1/secrets/projects/{project}/kubernetes/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/leases/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/notifications/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/outside-databases/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/placeholders", Home),
    ("DELETE", "/v1/secrets/projects/{project}/placeholders/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/public-certs/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/rotators/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/saas/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/shares/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/snowflake-accounts/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/ssh-cas/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/syncs/{id}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/transit/{name}", Home),
    ("DELETE", "/v1/secrets/projects/{project}/value-requests/{id}", Home),
    ("GET", "/.well-known/est/{ca}/cacerts", Home),
    ("GET", "/v1/secrets/acme/{ca}/directory", Home),
    ("GET", "/v1/secrets/acme/{ca}/new-nonce", Home),
    ("GET", "/v1/secrets/audit/jwks", Home),
    ("GET", "/v1/secrets/crl/{id}", Home),
    ("GET", "/v1/secrets/deleted", Home),
    ("GET", "/v1/secrets/est/{ca}/cacerts", Home),
    ("GET", "/v1/secrets/scep/{ca}", Home),
    ("GET", "/v1/secrets/scep/{ca}/{binding}", Home),
    ("GET", "/v1/secrets/findings", Home),
    ("GET", "/v1/secrets/health", Local),
    ("GET", "/v1/secrets/ocsp/{id}/{*request}", Home),
    ("GET", "/v1/secrets/oidc/.well-known/openid-configuration", Home),
    ("GET", "/v1/secrets/oidc/jwks", Home),
    ("GET", "/v1/secrets/policy", Home),
    ("GET", "/v1/secrets/policy/report", Home),
    ("GET", "/v1/secrets/projects/{project}", Local),
    ("GET", "/v1/secrets/projects/{project}/atlas-projects", Home),
    ("GET", "/v1/secrets/projects/{project}/audit", Home),
    ("GET", "/v1/secrets/projects/{project}/audit/sinks", Home),
    ("GET", "/v1/secrets/projects/{project}/audit/verify", Home),
    ("GET", "/v1/secrets/projects/{project}/aws-roles", Home),
    ("GET", "/v1/secrets/projects/{project}/aws-users", Home),
    ("GET", "/v1/secrets/projects/{project}/backup/latest", Home),
    ("GET", "/v1/secrets/projects/{project}/backup/schedule", Home),
    ("GET", "/v1/secrets/projects/{project}/cas", Home),
    ("GET", "/v1/secrets/projects/{project}/cas/{id}/acme", Home),
    ("GET", "/v1/secrets/projects/{project}/cas/{id}/acme/devices", Home),
    ("GET", "/v1/secrets/projects/{project}/cas/{id}/certificates", Home),
    ("GET", "/v1/secrets/projects/{project}/cas/{id}/est", Home),
    ("GET", "/v1/secrets/projects/{project}/cas/{id}/scep", Home),
    ("GET", "/v1/secrets/projects/{project}/cloud-accounts", Home),
    ("GET", "/v1/secrets/projects/{project}/compare", Home),
    ("GET", "/v1/secrets/projects/{project}/directories", Home),
    ("GET", "/v1/secrets/projects/{project}/environments", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/changes", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/changes/{seq}", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/deletion", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/digest", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/exports", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/folders", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/imports", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/insights", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/lasting-access", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/reach", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/requests", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/values", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}", Home),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp", Values),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/value", Values),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/versions", Local),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/versions/{version}/value", Values),
    ("GET", "/v1/secrets/projects/{project}/environments/{env}/values", Values),
    ("GET", "/v1/secrets/projects/{project}/events", Home),
    ("GET", "/v1/secrets/projects/{project}/gateways", Home),
    ("GET", "/v1/secrets/projects/{project}/github-apps", Home),
    ("GET", "/v1/secrets/projects/{project}/grid", Local),
    ("GET", "/v1/secrets/projects/{project}/health", Home),
    ("GET", "/v1/secrets/projects/{project}/identities", Home),
    ("GET", "/v1/secrets/projects/{project}/identities/{id}/machines", Home),
    ("GET", "/v1/secrets/projects/{project}/kms", Home),
    ("GET", "/v1/secrets/projects/{project}/kubernetes", Home),
    ("GET", "/v1/secrets/projects/{project}/leases", Home),
    ("GET", "/v1/secrets/projects/{project}/links", Home),
    ("GET", "/v1/secrets/projects/{project}/notifications", Home),
    ("GET", "/v1/secrets/projects/{project}/outside-databases", Home),
    ("GET", "/v1/secrets/projects/{project}/placeholders", Home),
    ("GET", "/v1/secrets/projects/{project}/public-certs", Home),
    ("GET", "/v1/secrets/projects/{project}/required", Home),
    ("GET", "/v1/secrets/projects/{project}/rotations", Home),
    ("GET", "/v1/secrets/projects/{project}/rotators", Home),
    ("GET", "/v1/secrets/projects/{project}/saas", Home),
    ("GET", "/v1/secrets/projects/{project}/shared", Home),
    ("GET", "/v1/secrets/projects/{project}/shares", Home),
    ("GET", "/v1/secrets/projects/{project}/snowflake-accounts", Home),
    ("GET", "/v1/secrets/projects/{project}/ssh-cas", Home),
    ("GET", "/v1/secrets/projects/{project}/suggestions", Home),
    ("GET", "/v1/secrets/projects/{project}/syncs", Home),
    ("GET", "/v1/secrets/projects/{project}/transit", Home),
    ("GET", "/v1/secrets/projects/{project}/transit/{name}/public", Home),
    ("GET", "/v1/secrets/projects/{project}/unstored/{fingerprint}", Home),
    ("GET", "/v1/secrets/projects/{project}/value-requests", Home),
    ("GET", "/v1/secrets/search", Home),
    ("GET", "/v1/secrets/shares/{id}", Home),
    ("GET", "/v1/secrets/value-requests/{token}", Home),
    ("GET", "/v1/secrets/whoami", Home),
    ("PATCH", "/v1/secrets/projects/{project}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/atlas-projects/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/audit/sinks/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/aws-roles/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/aws-users/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/cas/{id}/acme", Home),
    ("PATCH", "/v1/secrets/projects/{project}/cas/{id}/est/bindings/{binding}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/directories/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/environments/{env}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/github-apps/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/identities/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/kubernetes/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/outside-databases/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/public-certs/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/rotators/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/saas/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/snowflake-accounts/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/syncs/{id}", Home),
    ("PATCH", "/v1/secrets/projects/{project}/transit/{name}", Home),
    ("POST", "/.well-known/est/{ca}/simpleenroll", Home),
    ("POST", "/.well-known/est/{ca}/simplereenroll", Home),
    ("POST", "/v1/secrets/acme/{ca}/acct/{id}", Home),
    ("POST", "/v1/secrets/acme/{ca}/acct/{id}/orders", Home),
    ("POST", "/v1/secrets/acme/{ca}/authz/{id}", Home),
    ("POST", "/v1/secrets/acme/{ca}/cert/{id}", Home),
    ("POST", "/v1/secrets/acme/{ca}/chall/{id}", Home),
    ("POST", "/v1/secrets/acme/{ca}/key-change", Home),
    ("POST", "/v1/secrets/acme/{ca}/new-account", Home),
    ("POST", "/v1/secrets/acme/{ca}/new-order", Home),
    ("POST", "/v1/secrets/acme/{ca}/order/{id}", Home),
    ("POST", "/v1/secrets/acme/{ca}/order/{id}/finalize", Home),
    ("POST", "/v1/secrets/acme/{ca}/revoke-cert", Home),
    ("POST", "/v1/secrets/audit/key/rotate", Home),
    ("POST", "/v1/secrets/est/{ca}/simpleenroll", Home),
    ("POST", "/v1/secrets/est/{ca}/simplereenroll", Home),
    ("POST", "/v1/secrets/scep/{ca}", Home),
    ("POST", "/v1/secrets/scep/{ca}/{binding}", Home),
    ("POST", "/v1/secrets/issuer/rotate", Home),
    ("POST", "/v1/secrets/login", Home),
    ("POST", "/v1/secrets/login/bootstrap", Home),
    ("POST", "/v1/secrets/login/refresh", Home),
    ("POST", "/v1/secrets/ocsp/{id}", Home),
    ("POST", "/v1/secrets/projects/{project}/adopt", Home),
    ("POST", "/v1/secrets/projects/{project}/atlas-projects", Home),
    ("POST", "/v1/secrets/projects/{project}/audit/sinks", Home),
    ("POST", "/v1/secrets/projects/{project}/audit/sinks/{id}/test", Home),
    ("POST", "/v1/secrets/projects/{project}/aws-roles", Home),
    ("POST", "/v1/secrets/projects/{project}/aws-users", Home),
    ("POST", "/v1/secrets/projects/{project}/backup", Home),
    ("POST", "/v1/secrets/projects/{project}/backup/verify", Home),
    ("POST", "/v1/secrets/projects/{project}/cas", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/devices", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/devices/remove", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/eab", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/est/bindings", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/est/proxies", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/scep/bindings", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/renew", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/revoke", Home),
    ("POST", "/v1/secrets/projects/{project}/cas/{id}/sign", Home),
    ("POST", "/v1/secrets/projects/{project}/cloud-accounts", Home),
    ("POST", "/v1/secrets/projects/{project}/directories", Home),
    ("POST", "/v1/secrets/projects/{project}/environments", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/changes", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/decoys", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/diff", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/folders", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/import", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/promote", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/reach/cut-off", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/recover", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/requests", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/apply", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/close", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/reopen", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/review", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/lasting-access/{registration}/{id}/renew", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/approve", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/deny", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/withdraw", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/resolve", Values),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/rollback", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/purge", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/rotate", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp/verify", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/value-requests", Home),
    ("POST", "/v1/secrets/projects/{project}/environments/{env}/values/delta", Values),
    ("POST", "/v1/secrets/projects/{project}/gateways", Home),
    ("POST", "/v1/secrets/projects/{project}/github-apps", Home),
    ("POST", "/v1/secrets/projects/{project}/health/dismiss", Home),
    ("POST", "/v1/secrets/projects/{project}/health/reopen", Home),
    ("POST", "/v1/secrets/projects/{project}/identities", Home),
    ("POST", "/v1/secrets/projects/{project}/identities/{id}/bootstrap", Home),
    ("POST", "/v1/secrets/projects/{project}/identities/{id}/machines/prune", Home),
    ("POST", "/v1/secrets/projects/{project}/kms/rotate-data-key", Home),
    ("POST", "/v1/secrets/projects/{project}/kubernetes", Home),
    ("POST", "/v1/secrets/projects/{project}/leaks", Home),
    ("POST", "/v1/secrets/projects/{project}/leases/{id}/renew", Home),
    ("POST", "/v1/secrets/projects/{project}/notifications", Home),
    ("POST", "/v1/secrets/projects/{project}/outside-databases", Home),
    ("POST", "/v1/secrets/projects/{project}/outside-databases/{id}/rotate-admin", Home),
    ("POST", "/v1/secrets/projects/{project}/public-certs", Home),
    ("POST", "/v1/secrets/projects/{project}/public-certs/{id}/renew", Home),
    ("POST", "/v1/secrets/projects/{project}/public-certs/{id}/revoke", Home),
    ("POST", "/v1/secrets/projects/{project}/recover", Home),
    ("POST", "/v1/secrets/projects/{project}/restore", Home),
    ("POST", "/v1/secrets/projects/{project}/rotators", Home),
    ("POST", "/v1/secrets/projects/{project}/rotators/{id}/rotate-secret", Home),
    ("POST", "/v1/secrets/projects/{project}/saas", Home),
    ("POST", "/v1/secrets/projects/{project}/scan", Home),
    ("POST", "/v1/secrets/projects/{project}/shares", Home),
    ("POST", "/v1/secrets/projects/{project}/snowflake-accounts", Home),
    ("POST", "/v1/secrets/projects/{project}/ssh-cas", Home),
    ("POST", "/v1/secrets/projects/{project}/ssh-cas/{id}/sign-host", Home),
    ("POST", "/v1/secrets/projects/{project}/ssh-cas/{id}/sign-user", Home),
    ("POST", "/v1/secrets/projects/{project}/syncs", Home),
    ("POST", "/v1/secrets/projects/{project}/syncs/preview", Home),
    ("POST", "/v1/secrets/projects/{project}/syncs/{id}/run", Home),
    ("POST", "/v1/secrets/projects/{project}/transit", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/datakey", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/decrypt", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/encrypt", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/hmac", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/hmac/verify", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/rewrap", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/rotate", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/sign", Home),
    ("POST", "/v1/secrets/projects/{project}/transit/{name}/verify", Home),
    ("POST", "/v1/secrets/projects/{project}/validity", Home),
    ("POST", "/v1/secrets/regions/{region}/retire", Home),
    ("POST", "/v1/secrets/shares/{id}/open", Home),
    ("POST", "/v1/secrets/value-requests/{token}/answer", Home),
    ("PUT", "/v1/secrets/policy", Home),
    ("PUT", "/v1/secrets/projects/{project}/backup/schedule", Home),
    ("PUT", "/v1/secrets/projects/{project}/cas/{id}/chain", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/order", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/exports", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/imports", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/policy", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}", Home),
    ("PUT", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/hosts", Home),
    ("PUT", "/v1/secrets/projects/{project}/identities/{id}/jwks", Home),
    ("PUT", "/v1/secrets/projects/{project}/kms", Home),
    ("PUT", "/v1/secrets/projects/{project}/required", Home),
    ("PUT", "/v1/secrets/projects/{project}/syncs/{id}", Home),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_finds_its_routes_row_and_anything_else_goes_home() {
        let get = Method::GET;
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/secrets"), Local);
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/secrets/DB_URL"), Local);
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/secrets/DB_URL/value"), Values, "a reveal");
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/values"), Values);
        assert_eq!(served(&Method::POST, "/v1/secrets/projects/p/environments/production/values/delta"), Values);
        assert_eq!(served(&Method::POST, "/v1/secrets/projects/p/environments/production/diff"), Home);
        assert_eq!(served(&Method::PUT, "/v1/secrets/projects/p/environments/production/secrets/DB_URL"), Home, "a write");
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/secrets/"), Home, "an empty key matches no route");
        assert_eq!(served(&get, "/v1/secrets/nothing/here"), Home);
        assert_eq!(served(&get, "/v1/secrets/projects/p/environments/production/digest"), Home, "live links are read at the home");
        // What the home stamps with the seq after it: writes, not reads.
        let write = |m: &Method, p: &str| stamp(m, p) == roll_region::Stamp::Write;
        assert!(write(&Method::PUT, "/v1/secrets/projects/p/environments/production/secrets/DB_URL"));
        assert!(write(&Method::POST, "/v1/secrets/login"), "a login's grant is read back in a region");
        assert!(!write(&get, "/v1/secrets/projects/p/environments/production/secrets"));
        assert!(!write(&Method::POST, "/v1/secrets/projects/p/environments/production/resolve"), "a read by POST");
        assert!(!write(&Method::POST, "/v1/secrets/projects/p/transit/k/encrypt"));
        for p in POSTED_READS {
            assert!(ROUTES.iter().any(|(m, r, _)| *m == "POST" && r == p), "{p} is a POST route");
        }
    }
}
