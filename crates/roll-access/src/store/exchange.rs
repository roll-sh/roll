//! Token exchange (RFC 8693; docs/permissions.md, "Narrowing a token for a sub-agent"): a token's
//! holder makes a narrower child of it for a sub-agent. A child is a scoped token of its own
//! (`created_by` `exchange:<parent>`, `parent` the parent's id) that lives at most an hour and never
//! past its parent, acts as the parent's person, and is held to its parent on every lookup
//! ([`Store::lineage_holds`]). Revoking a parent revokes its children in the same write
//! ([`revoke_children`]).

use super::*;

/// `created_by` of a child: this, then its parent's id.
pub const EXCHANGED: &str = "exchange:";
/// How many exchanges deep a token may be: an agent's child, and that child's own child (an
/// orchestrator, its workers, a worker's tool). Deeper chains add nothing a wider fan-out at one of
/// these levels can't, and every lookup of a child walks its ancestors.
pub const MAX_EXCHANGE_DEPTH: usize = 2;
/// A child lives at most an hour (an OAuth access token's life): long enough for a sub-agent's
/// task, short enough that one never needs revoking to be gone.
pub const CHILD_MAX_MS: i64 = 3600 * 1000;
/// Live children one token holds at most: a fan-out of sub-agents, never a person's whole room
/// (or, for the operator's tokens, everyone's).
pub const MAX_LIVE_CHILDREN: usize = 20;

/// The grant a child was made from, from its `created_by`.
pub fn parent_of(g: &Grant) -> Option<&str> {
    g.created_by.strip_prefix(EXCHANGED)
}

/// What an approval ended with its token says (its card, the approvals list).
pub const ENDED_REVOKED: &str = "its token was revoked while it waited: a revoked token's request never runs";
pub const ENDED_SUSPENDED: &str = "its token was suspended while it waited: a suspended token's request never runs, whoever approves it";
pub const ENDED_PERSON: &str = "its token's person can't sign in any more: their tokens' requests never run, whoever approves them";
pub const ENDED_CUT_OFF: &str = "an admin cut its token's person off while it waited: their tokens' requests never run, whoever approves them";

/// The pending approvals of grant `root` and of every token exchanged from it, expired with
/// `why` (shown on their cards), inside the write that revokes or suspends it: an approver can't
/// let through what the gate refuses now (docs/permissions.md, "Suspending a grant"). The gate
/// reads the grant again after an approval anyway; this ends the cards. A client's change is its
/// person's consent, not a request: it's left. The approvals ended.
pub(crate) fn end_approvals(c: &code_sql::Conn<'_>, root: &str, now: i64, why: &str) -> Result<usize> {
    let (mut level, mut n) = (vec![root.to_string()], 0);
    for depth in 0..=MAX_EXCHANGE_DEPTH {
        for id in &level {
            n += c.execute(
                "UPDATE approvals SET state = 'expired', reason = ?, decided_at = ?, decided_by = 'roll', decided_seq = (SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals) \
                 WHERE grant_id = ? AND state = 'pending' AND method <> ?",
                params![why, now, id, crate::client_change::CLIENT_CHANGED],
            )?;
        }
        if depth == MAX_EXCHANGE_DEPTH {
            break;
        }
        let mut next = Vec::new();
        for p in &level {
            next.extend(c.query("SELECT id FROM grants WHERE parent = ?", [p.as_str()], |r| r.get::<_, String>(0))?);
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    Ok(n)
}

/// Every child of `parent`, and theirs, revoked with why, their secrets gone, inside a write; the
/// pending approvals of `parent` and of each of them ended ([`end_approvals`]).
pub(crate) fn revoke_children(c: &code_sql::Conn<'_>, parent: &str, now: i64, why: &str) -> Result<usize> {
    end_approvals(c, parent, now, ENDED_REVOKED)?;
    let mut level = vec![parent.to_string()];
    let mut n = 0;
    for _ in 0..MAX_EXCHANGE_DEPTH {
        let mut next = Vec::new();
        for p in &level {
            next.extend(c.query("SELECT id FROM grants WHERE parent = ?", [p.as_str()], |r| r.get::<_, String>(0))?);
        }
        for id in &next {
            n += c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, why, id])?;
            c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id.as_str()])?;
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    Ok(n)
}

impl Store {
    /// A child of `parent` (as it was looked up by its secret, which the caller checked): `new`'s
    /// rules and end, which the caller checked against it, as `parent`'s person, its addresses
    /// and request limit. The parent is checked again inside the write, so a revoke that lands
    /// first leaves no child behind. `audience`: the child's secret is for roll's MCP server only.
    pub fn create_child(&self, parent: &Grant, new: &NewGrant, audience: Option<&str>) -> Result<(Grant, String)> {
        check_name(&new.name)?;
        check_rules(&new.rules)?;
        let now = code_sql::now_ms();
        let Some(end) = new.expires_at.filter(|e| *e > now && *e <= now + CHILD_MAX_MS) else {
            return Err(Error::Internal("a child ends within the hour".into()));
        };
        let id = new_id("tok");
        let token = new_secret(TOKEN_PREFIX);
        let rules = serde_json::to_string(&new.rules).map_err(|e| Error::Internal(e.to_string()))?;
        let ip = serde_json::to_string(&parent.ip_allow).map_err(|e| Error::Internal(e.to_string()))?;
        let created_by = format!("{EXCHANGED}{}", parent.id);
        self.db.write(|c| {
            let live: Option<(Option<i64>, Option<i64>)> = c.query_row("SELECT revoked_at, expires_at FROM grants WHERE id = ?", [parent.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if !matches!(live, Some((None, e)) if e.is_none_or(|e| e >= end)) {
                return Err(Error::OAuth("invalid_grant", "the subject token isn't live".into()));
            }
            let children: i64 = c.query_row("SELECT COUNT(*) FROM grants WHERE parent = ? AND revoked_at IS NULL AND expires_at > ?", params![parent.id, now], |r| r.get(0))?;
            if children as usize >= MAX_LIVE_CHILDREN {
                return Err(Error::OAuth("invalid_request", format!("a token holds at most {MAX_LIVE_CHILDREN} live children: revoke one (POST /v1/access/oauth/revoke) or let it end")));
            }
            // The room any token takes: everyone's, and its person's.
            let count: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE {COUNTED_GRANTS}"), [now], |r| r.get(0))?;
            if count as usize >= MAX_GRANTS {
                return Err(Error::Conflict(format!("at most {MAX_GRANTS} tokens: revoke some first")));
            }
            if let Some(u) = &parent.user {
                let theirs: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE user_id = ? AND {COUNTED_GRANTS}"), params![u, now], |r| r.get(0))?;
                if theirs as usize >= USER_MAX_GRANTS {
                    return Err(Error::Conflict(format!("a person has at most {USER_MAX_GRANTS} live tokens and connections: revoke some first")));
                }
            }
            c.execute(
                "INSERT INTO grants (id, name, kind, rules, expires_at, ip_allow, created_by, created_at, rate_per_minute, user_id, ask_otherwise, hint, consented, parent) VALUES (?, ?, 'token', ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
                params![id, new.name.trim(), rules, end, ip, created_by, now, parent.rate_per_minute.map(i64::from), parent.user, new.ask_otherwise, hint(&token), parent.id],
            )?;
            // The flow guard's marks are the family's (`Store::mark`): a child starts with its
            // parent's, as its lookup read them.
            let (u, pr) = (&parent.taint.untrusted, &parent.taint.private);
            c.execute(
                "UPDATE grants SET untrusted_at = ?, untrusted_what = ?, private_at = ?, private_what = ? WHERE id = ?",
                params![u.as_ref().map(|m| m.0), u.as_ref().map(|m| m.1.clone()), pr.as_ref().map(|m| m.0), pr.as_ref().map(|m| m.1.clone()), id],
            )?;
            name_rules(c, &id)?;
            // No end on the secret itself: an ended `token` secret is a rotation's grace
            // (`in_grace`). The grant's end is the child's.
            c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience) VALUES (?, ?, 'token', NULL, ?, ?)", params![hash(&token), id, now, audience])?;
            Ok(())
        })?;
        Ok((self.get(&id)?, token))
    }

    /// How many exchanges `g` is from a token a person or the operator made (0 for one).
    pub fn exchange_depth(&self, g: &Grant) -> Result<usize> {
        let mut depth = 0;
        let mut at = parent_of(g).map(str::to_string);
        while let Some(p) = at {
            depth += 1;
            if depth > MAX_EXCHANGE_DEPTH {
                break;
            }
            at = parent_of(&self.get(&p)?).map(str::to_string);
        }
        Ok(depth)
    }

    /// A child is honoured only while each of its ancestors is (live, started, approved) and
    /// still covers its rules: a parent narrowed after the exchange narrows its children too.
    /// Its revoke reaches them in the same write already; this holds for every other way a
    /// parent stops. A token made otherwise holds trivially.
    /// The tokens exchanged from `id`, and from those, at most [`MAX_EXCHANGE_DEPTH`] deep
    /// (revoked ones too: a row of theirs is still theirs).
    pub fn descendants(&self, id: &str) -> Result<Vec<String>> {
        self.db.read(|c| {
            let (mut out, mut level) = (Vec::new(), vec![id.to_string()]);
            for _ in 0..MAX_EXCHANGE_DEPTH {
                let mut next = Vec::new();
                for p in &level {
                    next.extend(c.query("SELECT id FROM grants WHERE parent = ?", [p.as_str()], |r| r.get::<_, String>(0))?);
                }
                out.extend(next.iter().cloned());
                level = next;
            }
            Ok(out)
        })
    }

    /// The token `g` was exchanged from first (itself, if it wasn't): its family's name, which
    /// shares one bound of DPoP proofs on a node (`crate::dpop`). An ancestor gone is the last
    /// one found.
    pub fn family_root(&self, g: &Grant) -> String {
        let mut root = g.id.clone();
        let mut at = parent_of(g).map(str::to_string);
        for _ in 0..MAX_EXCHANGE_DEPTH {
            let Some(p) = at.take() else { break };
            root = p;
            at = self.get(&root).ok().and_then(|g| parent_of(&g).map(str::to_string));
        }
        root
    }

    pub fn lineage_holds(&self, g: &Grant, now: i64) -> Result<bool> {
        self.lineage_holds_with(g, now, None)
    }

    /// [`Store::lineage_holds`] with one grant's rules as proposed (`over`: its id and rules), as
    /// the policy what-if decides a child of a token whose rules it changes.
    pub fn lineage_holds_with(&self, g: &Grant, now: i64, over: Option<(&str, &roll_auth::scope::Scope)>) -> Result<bool> {
        let mut at = parent_of(g).map(str::to_string);
        for _ in 0..MAX_EXCHANGE_DEPTH {
            let Some(p) = at else { return Ok(true) };
            let mut parent = match self.get(&p) {
                Ok(parent) => parent,
                Err(Error::NotFound(_)) => return Ok(false),
                Err(e) => return Err(e),
            };
            if let Some((id, rules)) = over
                && id == parent.id
            {
                parent.rules = rules.clone();
            }
            if !parent.usable(now) || parent.decoy || !parent.rules.covers(&g.rules) {
                return Ok(false);
            }
            at = parent_of(&parent).map(str::to_string);
        }
        Ok(at.is_none())
    }
}
