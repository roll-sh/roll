//! The token list a page at a time (`GET /v1/access/tokens`, docs/permissions.md, "Listing
//! tokens"): filtered and ordered in the database, newest first, so no request reads every grant.
//! Each page's `activity` comes from the per-hour counters the audit writer keeps (`usage::count`),
//! never from a scan of the audit log.

use super::*;
use code_sql::Value as Sql;

/// Rows a page holds when the caller doesn't say, and at most.
pub const LIST_LIMIT: usize = 500;
pub const LIST_LIMIT_MAX: usize = 1000;

/// An hour, as the activity counters key it.
pub(crate) const HOUR_MS: i64 = 3_600_000;

/// A grant's state as the list filters it: live works now; suspended is stopped until resumed;
/// revoked and expired are over (a revoked one counts as revoked whenever it would have expired).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Live,
    Suspended,
    Revoked,
    Expired,
}

impl Status {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "live" => Self::Live,
            "suspended" => Self::Suspended,
            "revoked" => Self::Revoked,
            "expired" => Self::Expired,
            _ => return None,
        })
    }

    /// Its condition on `grants g`, and whether it takes now (its `?`).
    fn sql(self) -> (&'static str, bool) {
        match self {
            Self::Live => ("(g.revoked_at IS NULL AND (g.expires_at IS NULL OR g.expires_at > ?) AND g.suspended_at IS NULL)", true),
            Self::Suspended => ("(g.revoked_at IS NULL AND (g.expires_at IS NULL OR g.expires_at > ?) AND g.suspended_at IS NOT NULL)", true),
            Self::Revoked => ("g.revoked_at IS NOT NULL", false),
            Self::Expired => ("(g.revoked_at IS NULL AND g.expires_at IS NOT NULL AND g.expires_at <= ?)", true),
        }
    }
}

/// Where a page starts: after the row at (`created_at`, `id`), in the list's order. Opaque to
/// callers (base64url of `created_at.id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub created_at: i64,
    pub id: String,
}

impl Cursor {
    pub fn of(g: &Grant) -> Self {
        Self { created_at: g.created_at, id: g.id.clone() }
    }

    pub fn encode(&self) -> String {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{}.{}", self.created_at, self.id))
    }

    pub fn decode(s: &str) -> Option<Self> {
        use base64::Engine;
        let raw = String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()?).ok()?;
        let (at, id) = raw.split_once('.')?;
        Some(Self { created_at: at.parse().ok()?, id: id.to_string() })
    }
}

/// One page's question. `viewer`: a person sees only their own and those they sponsor (`None`:
/// every grant, the operator's view).
#[derive(Clone, Debug, Default)]
pub struct ListQuery {
    /// Workload tokens instead of tokens and connections.
    pub workloads: bool,
    pub viewer: Option<String>,
    /// Only this person's (`usr_…`).
    pub user: Option<String>,
    /// A substring of the name, id or hint, any case.
    pub q: Option<String>,
    /// Exactly this hint (`rlt_…a1b2`): a pasted token's, worked out by the caller.
    pub hint: Option<String>,
    /// Any of these states (empty: every state).
    pub statuses: Vec<Status>,
    /// Only those with a rule on this product by name, and (with `resource`) naming that resource:
    /// the database narrows it by `grant_names`; the caller checks the rules themselves.
    pub product: Option<String>,
    pub resource: Option<String>,
    /// Only those with a rule naming one of these (an org and its projects): the database narrows
    /// it by `grant_names`; the caller checks the rules themselves. Empty: no such filter.
    pub names: Vec<String>,
    pub after: Option<Cursor>,
    pub limit: usize,
}

/// `%…%` for `LIKE … ESCAPE '\'`, lower-cased.
fn contains(q: &str) -> String {
    let escaped = q.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{escaped}%")
}

impl Store {
    /// A page of grants, newest first, and whether more follow it. One indexed read
    /// (`grants_created`), whatever the filters.
    pub fn grants_page(&self, q: &ListQuery, now: i64) -> Result<(Vec<Grant>, bool)> {
        let mut sql = format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.kind {} 'workload'", if q.workloads { "=" } else { "<>" });
        let mut args: Vec<Sql> = Vec::new();
        if let Some(v) = &q.viewer {
            sql.push_str(" AND (g.user_id = ? OR g.sponsor = ?)");
            args.extend([Sql::Text(v.clone()), Sql::Text(v.clone())]);
        }
        if let Some(u) = &q.user {
            sql.push_str(" AND g.user_id = ?");
            args.push(Sql::Text(u.clone()));
        }
        if let Some(text) = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            sql.push_str(" AND (lower(g.name) LIKE ? ESCAPE '\\' OR lower(g.id) LIKE ? ESCAPE '\\' OR lower(COALESCE(g.hint, '')) LIKE ? ESCAPE '\\')");
            let like = contains(text);
            args.extend([Sql::Text(like.clone()), Sql::Text(like.clone()), Sql::Text(like)]);
        }
        if let Some(h) = &q.hint {
            sql.push_str(" AND g.hint = ?");
            args.push(Sql::Text(h.clone()));
        }
        if !q.statuses.is_empty() {
            sql.push_str(&format!(" AND ({})", q.statuses.iter().map(|s| s.sql().0).collect::<Vec<_>>().join(" OR ")));
            args.extend(q.statuses.iter().filter(|s| s.sql().1).map(|_| Sql::Int(now)));
        }
        if let Some(p) = &q.product {
            sql.push_str(" AND g.id IN (SELECT grant_id FROM grant_names WHERE product = ?");
            args.push(Sql::Text(p.clone()));
            if let Some(r) = &q.resource {
                sql.push_str(" AND name = ?");
                args.push(Sql::Text(r.clone()));
            }
            sql.push(')');
        }
        if !q.names.is_empty() {
            sql.push_str(&format!(" AND g.id IN (SELECT grant_id FROM grant_names WHERE name IN ({}))", vec!["?"; q.names.len()].join(", ")));
            args.extend(q.names.iter().map(|n| Sql::Text(n.clone())));
        }
        if let Some(c) = &q.after {
            sql.push_str(" AND (g.created_at < ? OR (g.created_at = ? AND g.id < ?))");
            args.extend([Sql::Int(c.created_at), Sql::Int(c.created_at), Sql::Text(c.id.clone())]);
        }
        sql.push_str(" ORDER BY g.created_at DESC, g.id DESC LIMIT ?");
        args.push(Sql::Int(q.limit as i64 + 1));
        let mut rows = self.db.read(|c| c.query(&sql, args.as_slice(), grant_row))?;
        let more = rows.len() > q.limit;
        rows.truncate(q.limit);
        Ok((rows, more))
    }

    /// The requests of each of `ids` in the last 24 hours (this hour and the 23 before), by
    /// decision: `grant id → (allowed, denied, asked)`, from the audit writer's hourly counters.
    pub fn activity(&self, ids: &[String], now: i64) -> Result<std::collections::HashMap<String, (i64, i64, i64)>> {
        let mut out = std::collections::HashMap::new();
        let since = now.div_euclid(HOUR_MS) - 23;
        for chunk in ids.chunks(500) {
            let sql = format!(
                "SELECT grant_id, SUM(allowed), SUM(denied), SUM(asked) FROM grant_activity WHERE hour >= ? AND grant_id IN ({}) GROUP BY grant_id",
                vec!["?"; chunk.len()].join(", ")
            );
            let mut args = vec![Sql::Int(since)];
            args.extend(chunk.iter().map(|id| Sql::Text(id.clone())));
            let rows = self.db.read(|c| c.query(&sql, args.as_slice(), |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)))))?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Every token and connection of `user`'s, revoked ones too, newest first (one indexed read,
    /// `grants_user`): their own data, whole, for their export. A person holds at most
    /// [`USER_MAX_GRANTS`] live ones.
    pub fn grants_of_user(&self, user: &str) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.user_id = ? AND g.kind <> 'workload' ORDER BY g.created_at DESC, g.id DESC"), [user], grant_row))?)
    }

    /// Every token and connection that isn't revoked, not workloads. Only for decisions that must
    /// see each one (roll secrets' reach and cut-offs), never an answer's list.
    pub fn unrevoked(&self) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.kind <> 'workload' AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id DESC"), (), grant_row))?)
    }

    /// The OAuth clients with a connection that isn't revoked (`user`'s, or anyone's), by id: one
    /// row per client, as many as are registered, never one per connection.
    pub fn connected_clients(&self, user: Option<&str>) -> Result<Vec<Client>> {
        let of = if user.is_some() { " AND user_id = ?" } else { "" };
        let sql = format!(
            "SELECT c.id, c.name, c.uri, c.redirect_uris, c.created_at, c.last_used_at, c.facts FROM oauth_clients c \
             WHERE c.id IN (SELECT client_id FROM grants WHERE client_id IS NOT NULL AND revoked_at IS NULL{of}) ORDER BY c.id"
        );
        let args: Vec<Sql> = user.map(|u| Sql::Text(u.to_string())).into_iter().collect();
        Ok(self.db.read(|c| {
            c.query(&sql, args.as_slice(), |r| {
                Ok(Client {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    uri: r.get(2)?,
                    redirect_uris: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    created_at: r.get(4)?,
                    last_used_at: r.get(5)?,
                    facts: r.get(6)?,
                })
            })
        })?)
    }
}
