//! Time-boxed elevation for people (docs/members-v1-1.md, "Time-boxed elevation"; docs/secrets.md,
//! "Time-boxed elevation for people"): a member asks for a role on one project, or one environment
//! of it, for a while, with a reason; someone else approves; their session grant has the role's
//! rules until then. Infisical's access requests, Akeyless's and Vault's control groups do the
//! same; this is their defaults or stricter (D13–D17, `roll_auth::roles::decisions`).
//!
//! It isn't a second permission system: an ask is an approval ([`ELEVATE`]), deciding is the
//! approvals' routes, and what it gives is rules on the person's session grant, decided by the one
//! evaluator. An elevation does the work only (D16): whatever decides for others reads the standing
//! rules ([`Access::standing_grant`], `Grants::try_standing`, the catalogue's `.standing()` rows).

use crate::store::{Approval, AuditEvent, ELEVATE, ElevationAsk, ElevationRow, TempRule, session_of};
use crate::{Access, Error, Result, new_id};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{Extensions, StatusCode};
use roll_auth::roles::{self, Role, decisions};
use roll_auth::scope::Scope;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// A person's session as the evaluator decides it: the grant (standing rules and live
/// elevations'), the standing rules alone, and each elevation's rules with its approval and end.
#[derive(Clone)]
pub struct Session {
    pub grant: roll_auth::Grant,
    pub standing: Arc<Scope>,
    /// Each live elevation's rules, as rules allowed for a while by an approval.
    pub elevations: Vec<TempRule>,
}

impl Session {
    /// The grant with its standing rules only.
    pub fn standing_grant(&self) -> roll_auth::Grant {
        roll_auth::Grant { scope: self.standing.clone(), ..self.grant.clone() }
    }

    /// The elevation that lets it do `needs` on `target` when the standing rules don't: its
    /// approval and its end, for the request's `roll_auth::Approved`.
    pub fn elevated_for(&self, target: &roll_auth::scope::Target, needs: &[roll_auth::scope::Action]) -> Option<(String, i64)> {
        use roll_auth::scope::Outcome;
        if needs.iter().all(|a| self.standing.outcome(target, *a) == Outcome::Allow) {
            return None;
        }
        let t = self.elevations.iter().filter(|t| needs.iter().any(|a| Scope(vec![t.rule.clone()]).outcome(target, *a) == Outcome::Allow)).max_by_key(|t| t.until)?;
        Some((t.approval.clone()?, t.until))
    }
}

/// Whether a live elevation reaches what `g` does (D19): a person's session, and `roll login`'s
/// connection (roll's own CLI), never another of their tokens.
pub fn reaches(g: &crate::store::Grant) -> bool {
    g.kind == "session" || decisions::ELEVATION_REACHES_OTHER_TOKENS || (g.kind == "oauth" && g.client.as_ref().is_some_and(crate::store::first_party))
}

/// The weakest of `roles` whose elevation on `project`, in the environment `target` is in, would
/// allow `action` there.
pub(crate) fn offered(roles: &[Role], project: &str, target: &roll_auth::scope::Target, action: roll_auth::scope::Action) -> Option<Role> {
    use roll_auth::scope::{Outcome, Target};
    let Target::One(r) = target else { return None };
    let at = r.project.as_deref().or(r.id.as_deref().filter(|_| r.product == "secrets"));
    if at != Some(project) {
        return None;
    }
    roles.iter().copied().find(|role| Scope(roles::elevation_rules(project, *role, r.environment.as_deref())).outcome(target, action) == Outcome::Allow)
}

impl Session {
    /// The session as a token that no elevation reaches acts within it (D19): its standing rules.
    pub fn without_elevations(self) -> Session {
        Session { grant: self.standing_grant(), standing: self.standing, elevations: Vec::new() }
    }
}

impl Access {
    /// The session grant person `user`'s token `grant` (its id) acts within now (D19): with their
    /// live elevations for `roll login`'s connection, their standing rules for any other token.
    pub fn within_grant(&self, grant: &str, user: &str) -> Result<roll_auth::Grant> {
        Ok(self.session_within(grant, user)?.grant)
    }

    /// [`Access::within_grant`], with the elevations in it.
    pub(crate) fn session_within(&self, grant: &str, user: &str) -> Result<Session> {
        let reach = self.store.get(grant).is_ok_and(|g| reaches(&g));
        let s = self.session(user, None)?;
        Ok(if reach { s } else { s.without_elevations() })
    }

    /// What person `user`, refused `action` on `target` of `product`, could ask for instead
    /// (docs/members-v1-1.md, "Asking"): `{project, role, action, environments, url}`, the weakest
    /// role their project's policy lets them ask for whose rules allow it. `None`: no policy, or it's
    /// off, they aren't a member, or no elevation would allow it (the project itself, which an
    /// elevation never manages). Read on each refusal, never cached.
    pub fn elevation_offer(&self, user: &str, target: &roll_auth::scope::Target, action: roll_auth::scope::Action, product: &str) -> Option<Value> {
        use roll_auth::scope::Target;
        if product == "workspace" {
            return None;
        }
        let r = match target {
            Target::One(r) => r,
            _ => return None,
        };
        let project = r.project.clone().or_else(|| r.id.clone().filter(|_| product == "secrets"))?;
        let role = offered(&self.elevation_roles(user, &project)?, &project, target, action)?;
        let env = r.environment.as_deref();
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        q.append_pair("elevate", role.as_str());
        if let Some(e) = env {
            q.append_pair("env", e);
        }
        let url = format!("{}/dashboard/projects/{project}/members?{}", self.web_url(), q.finish());
        Some(json!({ "project": project, "role": role, "action": action, "environments": env.map(|e| vec![e]), "url": url }))
    }

    /// The roles `project`'s policy lets its member `user` ask for, weakest first; `None` when it's
    /// off, or they aren't one.
    pub(crate) fn elevation_roles(&self, user: &str, project: &str) -> Option<Vec<Role>> {
        let ws = self.workspace.get()?;
        if !ws.reaches(project, user).ok()? {
            return None;
        }
        let policy = ws.elevation_policy(roll_workspace::Scope::All, project).ok().filter(|p| p.enabled)?;
        Some([Role::Developer, Role::Admin].into_iter().filter(|role| policy.roles.contains(role)).collect())
    }

    /// `user`'s session now: their memberships' rules (their own and their groups': the standing
    /// rules), plus each live elevation on a project they're still a standing member of. Two
    /// indexed reads, never cached; a failed read fails the request, never falls back to fewer
    /// or more rules.
    pub fn session(&self, user: &str, session: Option<&str>) -> Result<Session> {
        self.session_at(user, session, code_sql::now_ms())
    }

    /// [`Access::session`] as of `now` (Unix ms): which elevations are live then.
    pub fn session_at(&self, user: &str, session: Option<&str>, now: i64) -> Result<Session> {
        let memberships = match self.workspace.get() {
            Some(ws) => ws.memberships_of(user).map_err(|e| Error::Internal(format!("reading memberships: {e}")))?,
            None => Vec::new(),
        };
        let mut standing = roles::session_scope(&memberships);
        standing.0.extend(self.shared_with(user, &memberships)?.iter().flat_map(roles::shared_rules));
        let standing = Arc::new(standing);
        let mut elevations = Vec::new();
        for e in self.store.live_elevations(user, now)? {
            if !memberships.iter().any(|m| m.project == e.project_id) {
                continue;
            }
            for rule in roles::elevation_rules(&e.project_id, e.role(), e.environment.as_deref()) {
                elevations.push(TempRule { rule, until: e.until, approval: Some(e.id.clone()), gated: true });
            }
        }
        let scope = if elevations.is_empty() { standing.clone() } else { Arc::new(Scope(standing.0.iter().cloned().chain(elevations.iter().map(|t| t.rule.clone())).collect())) };
        let id = session.map_or_else(|| session_of(user), str::to_string);
        let grant = roll_auth::Grant { id: id.into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope, user: Some(user.into()), ask_otherwise: false, consented: false };
        Ok(Session { grant, standing, elevations })
    }

    /// What's shared one by one with the projects `user` is in (docs/workspace.md, "Sharing one thing").
    pub(crate) fn shared_with(&self, user: &str, memberships: &[roles::Membership]) -> Result<Vec<roles::SharedThing>> {
        let Some(ws) = self.workspace.get() else { return Ok(Vec::new()) };
        ws.shared_with_person(user, memberships).map_err(|e| Error::Internal(format!("reading what's shared with them: {e}")))
    }

    /// `user`'s session grant with their standing rules only: what decides for others reads this.
    pub fn standing_grant(&self, user: &str) -> Result<roll_auth::Grant> {
        Ok(self.session(user, None)?.standing_grant())
    }

    /// The gates an elevation's approval must pass, in order: the project's policy, then each of
    /// roll's approval rules covering anything the elevation would give. `Err`: one of the two
    /// policies couldn't be read, so nobody knows them all.
    pub(crate) fn elevation_gates(&self, a: &Approval) -> Result<Vec<ElevationGate>> {
        let project = a.resource.clone().unwrap_or_default();
        let policy = match self.workspace.get().map(|ws| ws.elevation_policy(roll_workspace::Scope::All, &project)) {
            Some(Ok(p)) => p,
            None | Some(Err(roll_workspace::Error::NotFound(_))) => Default::default(),
            Some(Err(e)) => {
                tracing::warn!(error = %e, project, "reading a project's elevation policy");
                return Err(crate::guardrails::unsure());
            }
        };
        // Protected, or naming none (every environment, production too), or not known: the
        // stricter count.
        let protected = a.environment.as_deref().is_none_or(|env| self.resolvers.protected.get("secrets").is_none_or(|f| f(&project, env) != Ok(Some(false))));
        let mut gates = vec![ElevationGate { approvals: if protected { policy.protected_approvals } else { policy.approvals }, approvers: policy.approvers.clone(), roll: None }];
        let role = Role::parse(&a.action).unwrap_or(Role::Admin);
        let rules = roles::elevation_rules(&project, role, a.environment.as_deref());
        for r in self.policy_now()?.approval_rules.into_iter().filter(|g| rules.iter().any(|rule| g.covers_rule(rule))) {
            gates.push(ElevationGate { approvals: r.approvals, approvers: r.approvers.clone().unwrap_or_default(), roll: Some(r) });
        }
        Ok(gates)
    }

    /// Whether `by` counts toward `gate` of the elevation `a`, as they are now. Never its
    /// requester, under any name; never the operator's token, which anyone may hold.
    pub(crate) fn elevation_counts(&self, a: &Approval, gate: &ElevationGate, by: &str) -> bool {
        let requester = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id);
        if by == requester || by == "operator" {
            return false;
        }
        // One of roll's own rules: who counts is the one decision ordinary approvals make too.
        if let Some(r) = &gate.roll {
            return self.rule_counts(r, by);
        }
        let Some(people) = self.people.get() else { return false };
        // Someone who can't sign in counts for nothing.
        let Ok(Some(p)) = people.person_now(by) else { return false };
        if p.admin && decisions::ELEVATION_ADMINS_APPROVE {
            return true;
        }
        let Some(ws) = self.workspace.get() else { return false };
        let project = a.resource.as_deref().unwrap_or_default();
        // Their standing role: direct or a group's, never an elevation.
        let role = || ws.role_in(project, by).ok().flatten();
        gate.approvers.iter().any(|x| match x.as_str() {
            "role:admin" => role().is_some_and(|r| r >= Role::Admin),
            "role:owner" => role() == Some(Role::Owner),
            g if g.starts_with("group:") => ws.in_group(&g["group:".len()..], by).unwrap_or(false),
            u => u == by,
        })
    }

    /// The gates with how many approvals each has now (for whoever reads the approval: none are
    /// shown while they can't be read; deciding reads them again).
    pub(crate) fn elevation_gated(&self, a: &Approval) -> Vec<crate::store::Gate> {
        self.elevation_gates(a)
            .unwrap_or_default()
            .into_iter()
            .map(|g| crate::store::Gate { approved: a.approved_by.iter().filter(|b| self.elevation_counts(a, &g, b)).count(), approvals: g.approvals, approvers: Some(g.approvers) })
            .collect()
    }

    /// Whether `user` may approve this elevation now: it's waiting, and they count for a gate.
    pub(crate) fn may_approve_elevation(&self, a: &Approval, user: &str) -> Result<bool> {
        Ok(a.state == "pending" && self.elevation_gates(a)?.iter().any(|g| self.elevation_counts(a, g, user)))
    }

    /// Decide an elevation's approval as `by`. Approving: `by` counts for one of its gates (never
    /// its requester: 403 `own_request`; else 403 `not_approver`), and once every gate has its
    /// approvals, counted again now, it starts in the same write. Denying: anyone who may decide.
    pub(crate) fn decide_elevation(&self, id: &str, approve: bool, by: &str, reason: Option<&str>) -> Result<Approval> {
        // Counted and started in one write over the approvals as they were read: another one
        // landing in between has the count taken again, never short.
        crate::counted_again(|| self.decide_elevation_once(id, approve, by, reason))
    }

    fn decide_elevation_once(&self, id: &str, approve: bool, by: &str, reason: Option<&str>) -> Result<Approval> {
        let found = self.store.approval(id)?;
        let requester = found.grant_id.strip_prefix("session:").unwrap_or(&found.grant_id).to_string();
        // Approving takes roll's policy as it's stored now; denying asks nothing of it.
        let gates = if approve {
            self.policy_stored()?;
            self.elevation_gates(&found)?
        } else {
            Vec::new()
        };
        if approve {
            if by == requester {
                return Err(Error::Code(403, "own_request", "this is your own elevation: someone else approves it".into()));
            }
            if !gates.iter().any(|g| self.elevation_counts(&found, g, by)) {
                let why = if by == "operator" { "the operator's token never counts toward an elevation: an admin account approves it, signed in" } else { "you aren't one of this elevation's approvers" };
                return Err(Error::Code(403, "not_approver", why.into()));
            }
        }
        // Who counts, read now for each approval so far and this one, by name: the write takes
        // them only over the same approvals (else "moved", and it's counted again).
        let mut who = found.approved_by.clone();
        who.push(by.to_string());
        let counted: std::collections::HashMap<String, Vec<bool>> = who.iter().map(|w| (w.clone(), gates.iter().map(|g| self.elevation_counts(&found, g, w)).collect())).collect();
        let enough = |list: &[String]| gates.iter().enumerate().all(|(i, g)| list.iter().filter(|w| counted.get(*w).is_some_and(|c| c[i])).count() >= usize::from(g.approvals));
        let project = found.resource.clone().unwrap_or_default();
        let member = self.workspace.get().is_some_and(|ws| ws.reaches(&project, &requester).unwrap_or(false));
        let decided = self.store.decide_elevation(id, approve, by, reason, &found.approved_by, &enough, (!member).then_some("not a member of the project"))?;
        self.elevation_audit(if approve { "elevation.approve" } else { "elevation.deny" }, &decided, None, by, reason);
        if decided.state == "approved"
            && let Ok(Some(row)) = self.store.elevation_row(id)
        {
            let what = if row.ended_at.is_some() { "elevation.end" } else { "elevation.start" };
            self.elevation_audit(what, &decided, Some(&row), "roll", row.ended_why.as_deref());
        }
        self.tell_elevations();
        Ok(self.gated(decided))
    }

    /// The sweep (every minute, on every node; a claim keeps each row's audit to one): elevations
    /// whose time is up get their `elevation.expire`; live ones whose person isn't a standing member
    /// of the project any more end (the grant has dropped them already); asks from someone who
    /// isn't a member any more are denied. Being late never extends anything: the grant reads
    /// `until` on every request.
    pub fn sweep_elevations(&self) -> Result<usize> {
        let now = code_sql::now_ms();
        let mut n = 0;
        for row in self.store.claim_expired_elevations(now)? {
            if let Ok(a) = self.store.approval(&row.id) {
                self.elevation_audit(if row.ended_at.is_some() { "elevation.end" } else { "elevation.expire" }, &a, Some(&row), "roll", row.ended_why.as_deref());
            }
            n += 1;
        }
        let Some(ws) = self.workspace.get() else { return Ok(n) };
        for row in self.store.all_live_elevations(now)? {
            if ws.reaches(&row.project_id, &row.user_id).map_err(|e| Error::Internal(e.to_string()))? {
                continue;
            }
            if let Some(ended) = self.store.end_elevation(&row.id, "roll", Some("no longer a member of the project"))?
                && let Ok(a) = self.store.approval(&row.id)
            {
                self.elevation_audit("elevation.end", &a, Some(&ended), "roll", ended.ended_why.as_deref());
                n += 1;
            }
        }
        for a in self.store.pending_elevations(500)? {
            let requester = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id);
            let project = a.resource.as_deref().unwrap_or_default();
            if !ws.reaches(project, requester).map_err(|e| Error::Internal(e.to_string()))? {
                let why = "not a member of the project any more";
                if let Ok(d) = self.store.decide_elevation(&a.id, false, "roll", Some(why), &a.approved_by, &|_| false, None) {
                    self.elevation_audit("elevation.deny", &d, None, "roll", Some(why));
                    n += 1;
                }
            }
        }
        self.tell_elevations();
        Ok(n)
    }

    /// What follows each start and end ([`Access::on_elevation`]: roll secrets' chain rows), from
    /// the elevations' outbox: claimed in one write, so one node tells each; one whose hook failed
    /// is told again on the next round (the sweep's, every minute).
    pub fn tell_elevations(&self) {
        let rows = match self.store.claim_untold_elevations(code_sql::now_ms()) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "claiming elevations' starts and ends to tell");
                return;
            }
        };
        let hooks = self.elevation_hooks.read().unwrap_or_else(|e| e.into_inner());
        for (row, end) in rows {
            // Told only once every hook has run: a node that stops in between leaves the claim to
            // lapse (`CLAIM_MS`), and another tells it again (the hooks are idempotent).
            match hooks.iter().find_map(|h| h(&row, end).err()) {
                None => {
                    if let Err(e) = self.store.told_elevation(&row.id, end) {
                        tracing::warn!(error = %e, elevation = %row.id, "marking an elevation's start or end told; told again later");
                    }
                }
                Some(e) => {
                    tracing::warn!(error = %e, elevation = %row.id, "telling an elevation's start or end; told again next round");
                    let _ = self.store.untell_elevation(&row.id, end);
                }
            }
        }
    }

    /// The people who may approve elevation `a`, mailed once it's asked (best effort, at most 20,
    /// never its requester): a link to the approvals page, never a button that decides from the
    /// mail. Roll's admin accounts decide it too (D15), and see it on the page.
    fn mail_approvers(&self, a: &Approval) {
        let (Some(ws), Some(gate)) = (self.workspace.get(), self.elevation_gates(a).unwrap_or_default().into_iter().next()) else { return };
        let project = a.resource.as_deref().unwrap_or_default();
        let requester = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id);
        let mut who: Vec<String> = Vec::new();
        for x in &gate.approvers {
            let found: Vec<String> = match x.as_str() {
                "role:admin" => ws.roles_in(project).unwrap_or_default().into_iter().filter(|(_, r)| *r >= Role::Admin).map(|(u, _)| u).collect(),
                "role:owner" => ws.roles_in(project).unwrap_or_default().into_iter().filter(|(_, r)| *r == Role::Owner).map(|(u, _)| u).collect(),
                g if g.starts_with("group:") => ws.group_members(None, &g["group:".len()..], "", 40).unwrap_or_default().into_iter().map(|m| m.user).collect(),
                u => vec![u.to_string()],
            };
            who.extend(found);
        }
        who.retain(|u| u != requester);
        who.sort();
        who.dedup();
        let name = ws.get(roll_workspace::Scope::All, project).map(|p| p.name).unwrap_or_else(|_| project.to_string());
        let at = a.environment.as_deref().map(|e| format!(" ({e})")).unwrap_or_default();
        let subject = format!("{} asks for {} on {name}{at}", a.grant_name, a.action);
        let through = a.args["via"].as_str().map(|v| format!(" It was asked through their token \"{}\", not from their session.", v.chars().filter(|c| !c.is_control()).take(80).collect::<String>())).unwrap_or_default();
        let text = format!(
            "{} asks for {} on {name}{at} for {}.{through} See why, and approve or deny it, at {}/dashboard/access/approvals?id={}. It waits 24 hours.\n\nOnly their sessions and roll login use an elevation; their other tokens don't.\n",
            a.grant_name,
            a.action,
            a.args["for"].as_str().unwrap_or("a while"),
            self.web_url(),
            a.id,
        );
        for u in who.iter().take(crate::MAX_DECIDERS_MAILED) {
            self.tell(Some(u), None, subject.clone(), text.clone());
        }
    }

    /// An elevation's row in roll's audit log: the requester, the project, the role, the
    /// environment, `for`, `until` and the reason; who did it and why.
    fn elevation_audit(&self, action: &str, a: &Approval, row: Option<&ElevationRow>, by: &str, why: Option<&str>) {
        let requester = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id).to_string();
        self.store.audit(&AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: None,
            grant_name: None,
            source: "access".into(),
            tool: None,
            method: String::new(),
            route: String::new(),
            product: Some("workspace".into()),
            action: Some(action.into()),
            resource: a.resource.clone(),
            decision: "allow".into(),
            approval: Some(a.id.clone()),
            status: 200,
            args: Some(json!({
                "by": by,
                "requester": requester,
                "role": a.action,
                "environment": a.environment,
                "for": a.args["for"],
                "reason": a.args["reason"],
                "until": row.map(|r| r.until),
                "approved_by": row.map(|r| r.approved_by.clone()).unwrap_or_else(|| a.approved_by.clone()),
                "why": why,
            })),
            ip: None,
            duration_ms: 0,
            client: None,
            user: Some(if by.starts_with("usr_") { by.to_string() } else { requester }),
            connection: None,
            rule: None,
            outcome: None,
        });
    }

    /// An elevation as its routes answer it.
    pub(crate) fn elevation_view(&self, a: &Approval, row: Option<&ElevationRow>) -> Value {
        let now = code_sql::now_ms();
        let state = match (a.state.as_str(), row) {
            ("pending", _) => "pending",
            ("unconfirmed", _) => "unconfirmed",
            ("expired", None) => "expired",
            ("denied", _) => "denied",
            (_, Some(r)) if r.live(now) => "active",
            (_, Some(r)) if r.ended_at.is_some() => "ended",
            _ => "expired",
        };
        let gates = if state == "pending" { self.elevation_gated(a) } else { Vec::new() };
        let user = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id);
        json!({
            "id": a.id,
            "user": user,
            "handle": a.grant_name,
            "project": a.resource,
            "role": a.action,
            "environment": a.environment,
            "for": a.args["for"],
            "reason": a.args["reason"],
            "summary": a.summary,
            // A token's ask waits for its person: where they confirm it, signed in.
            "confirm_url": (state == "unconfirmed").then(|| format!("{}/dashboard/projects/{}/members?confirm={}", self.web_url(), a.resource.as_deref().unwrap_or_default(), a.id)),
            "via": a.args["via"],
            "state": state,
            "gates": gates,
            "approved_by": row.map_or_else(|| a.approved_by.clone(), |r| r.approved_by.clone()),
            "created_at": a.created_at,
            "expires_at": (state == "pending").then_some(a.expires_at),
            "decided_by": (state == "denied").then(|| a.decided_by.clone()).flatten(),
            "denied_why": (state == "denied").then(|| a.reason.clone()).flatten(),
            "granted_at": row.map(|r| r.granted_at),
            "until": row.map(|r| r.until),
            "ended_at": row.and_then(|r| r.ended_at),
            "ended_by": row.and_then(|r| r.ended_by.clone()),
            "ended_why": row.and_then(|r| r.ended_why.clone()),
        })
    }

    /// Whether `user` may see elevation `a`: its requester, someone who may decide it, a standing
    /// admin of its project.
    fn sees_elevation(&self, a: &Approval, user: &str) -> Result<bool> {
        let requester = a.grant_id.strip_prefix("session:").unwrap_or(&a.grant_id);
        // Unconfirmed, it's its person's alone until they confirm it (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`).
        if a.state == "unconfirmed" {
            return Ok(user == requester);
        }
        Ok(user == requester || a.approved_by.iter().any(|b| b == user) || self.standing_admin_of(a, user) || self.may_approve_elevation(a, user)?)
    }

    /// Whether `user` is a standing admin (or owner) of elevation `a`'s project.
    fn standing_admin_of(&self, a: &Approval, user: &str) -> bool {
        self.workspace.get().is_some_and(|ws| ws.role_in(a.resource.as_deref().unwrap_or_default(), user).ok().flatten().is_some_and(|r| r >= Role::Admin))
    }
}

/// One gate of an elevation: the project's policy (`roll: None`), or one of roll's approval rules.
pub(crate) struct ElevationGate {
    pub approvals: u8,
    pub approvers: Vec<String>,
    pub roll: Option<crate::ApprovalRule>,
}

// ── routes (`/v1/access/elevations`; rolld's gate: a person's own) ──

type S = State<Arc<Access>>;

/// Who is asking about elevations: the person (their session, or a token of theirs), or the
/// operator (their token, or an admin account).
enum Asker {
    Operator(String),
    Session(String, String),
    /// A person's token: the person, and the token's name.
    Token(String, String),
}

fn asker(a: &Access, ext: &Extensions) -> Result<Asker> {
    match crate::api::who(a, ext)? {
        crate::api::Who::Operator => Ok(Asker::Operator(crate::api::actor(ext))),
        crate::api::Who::User(u) => Ok(Asker::Session(u.user, u.handle)),
        crate::api::Who::Grant(g) => match g.user.as_deref() {
            Some(u) => Ok(Asker::Token(u.to_string(), g.name.to_string())),
            None => Err(Error::Forbidden("elevations are people's: the operator's tokens neither ask for nor end them".into())),
        },
    }
}

async fn blocking<T: Send + 'static>(a: Arc<Access>, f: impl FnOnce(&Access) -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(move || f(&a)).await.map_err(|e| Error::Internal(e.to_string()))?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskBody {
    project: String,
    role: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(rename = "for")]
    length: String,
    reason: String,
}

/// `POST /v1/access/elevations`: a member asks, with their session (a token never asks for its
/// person: an agent asks with a token access request, which its person decides).
pub(crate) async fn ask(State(a): S, ext: Extensions, body: axum::body::Bytes) -> Result<(StatusCode, Json<Value>)> {
    let (user, handle, via) = match asker(&a, &ext)? {
        Asker::Session(u, h) => (u, h, None),
        Asker::Token(u, name) if decisions::TOKENS_ASK_FOR_ELEVATION => {
            let handle = a.people.get().and_then(|p| p.person_now(&u).ok().flatten()).map(|p| p.handle).ok_or_else(|| Error::Unauthorized("the token's person can't sign in".into()))?;
            (u, handle, Some(name))
        }
        Asker::Token(..) => return Err(Error::Forbidden("asking for an elevation takes the person's session (the dashboard), never a token".into())),
        Asker::Operator(_) => return Err(Error::BadRequest("the operator, and roll's admin accounts, have every project's rules: there's nothing to elevate".into())),
    };
    let b: AskBody = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let view = blocking(a, move |a| {
        let ws = a.workspace.get().ok_or_else(|| Error::NotFound(format!("no project {}", b.project)))?;
        // A stranger to the project gets what a missing one gets.
        if !ws.reaches(&b.project, &user).map_err(|e| Error::Internal(e.to_string()))? {
            return Err(Error::NotFound(format!("no project {}", b.project)));
        }
        let policy = ws.elevation_policy(roll_workspace::Scope::All, &b.project).map_err(|e| Error::Internal(e.to_string()))?;
        if !policy.enabled {
            return Err(Error::Code(403, "elevation_off", format!("project {} doesn't take elevation requests: a project admin turns them on in its settings", b.project)));
        }
        let role = Role::parse(&b.role).filter(|r| policy.roles.contains(r)).ok_or_else(|| Error::BadRequest(format!("role is one of {}", policy.roles.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", "))))?;
        let for_ms = roll_workspace::elevation::length_ms(&b.length).ok_or_else(|| Error::BadRequest(format!("for is one of {}", roll_workspace::elevation::LENGTHS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "))))?;
        if for_ms > policy.max_ms() {
            return Err(Error::BadRequest(format!("project {}'s policy allows {} at most", b.project, policy.max_for)));
        }
        let reason = b.reason.trim();
        if reason.is_empty() || reason.chars().count() > 500 || reason.chars().any(char::is_control) {
            return Err(Error::BadRequest("reason is 1 to 500 characters on one line: the approvers read it".into()));
        }
        if let Some(env) = &b.environment
            && (env.is_empty() || env.len() > 100 || !env.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        {
            return Err(Error::BadRequest("environment is one environment's name".into()));
        }
        if b.environment.as_deref().is_some_and(roll_auth::scope::names_one_preview) {
            return Err(Error::BadRequest("a preview's own environment (pv-…) is never matched: ask for \"preview\", which stands for all of them".into()));
        }
        let name = ws.get(roll_workspace::Scope::All, &b.project).map(|p| p.name).unwrap_or_else(|_| b.project.clone());
        let at = b.environment.as_deref().map(|e| format!(" ({e})")).unwrap_or_default();
        let through = via.as_deref().map(|v| format!(" (asked through their token {v})")).unwrap_or_default();
        let summary = format!("{handle} asks for {} on {name}{at} for {}{through}: {reason}", role.as_str(), b.length);
        // A token's ask waits for its person to confirm it in their session: nobody else sees it,
        // nor is mailed, until then (D19's reach makes a prompt-injected agent's ask worth a check).
        let unconfirmed = via.is_some() && decisions::TOKEN_ELEVATION_ASKS_NEED_THE_PERSON;
        let (found, new) = a.store.ask_elevation(&ElevationAsk { user: &user, handle: &handle, project: &b.project, role: role.as_str(), environment: b.environment.as_deref(), for_ms, length: &b.length, reason, summary, via: via.as_deref(), unconfirmed })?;
        if new {
            a.elevation_audit("elevation.ask", &found, None, &user, None);
            if found.state == "pending" {
                a.mail_approvers(&found);
            }
        }
        Ok(a.elevation_view(&found, None))
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(view)))
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    project: Option<String>,
    state: Option<String>,
    /// `1`: only the caller's own.
    mine: Option<String>,
    limit: Option<usize>,
}

/// `GET /v1/access/elevations`: the caller's own, and (signed in) those they may decide; the
/// operator sees every one.
pub(crate) async fn list(State(a): S, ext: Extensions, Query(q): Query<ListQuery>) -> Result<Json<Value>> {
    let asker = asker(&a, &ext)?;
    let mine = q.mine.as_deref().is_some_and(|m| matches!(m, "1" | "true"));
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    if let Some(s) = q.state.as_deref().filter(|s| !crate::store::ELEVATION_STATES.contains(s)) {
        return Err(Error::BadRequest(format!("state is one of {}, not {s}", crate::store::ELEVATION_STATES.join(", "))));
    }
    let list = blocking(a, move |a| {
        let mut found = match &asker {
            Asker::Operator(_) if !mine => a.store.elevation_approvals(None, limit)?,
            Asker::Operator(by) => a.store.elevation_approvals(Some(by), limit)?,
            Asker::Session(u, _) | Asker::Token(u, _) => a.store.elevation_approvals(Some(u), limit)?,
        };
        if let Asker::Session(u, _) = &asker
            && !mine
        {
            for x in a.store.pending_elevations(500)? {
                if !found.iter().any(|f| f.id == x.id) && a.may_approve_elevation(&x, u)? {
                    found.push(x);
                }
            }
            found.sort_by_key(|x| std::cmp::Reverse(x.created_at));
            found.truncate(limit);
        }
        let ids: Vec<String> = found.iter().map(|x| x.id.clone()).collect();
        let rows = a.store.elevation_rows(&ids)?;
        Ok(found
            .iter()
            .filter(|x| q.project.as_deref().is_none_or(|p| x.resource.as_deref() == Some(p)))
            .map(|x| a.elevation_view(x, rows.iter().find(|r| r.id == x.id)))
            .filter(|v| q.state.as_deref().is_none_or(|s| v["state"] == s))
            .collect::<Vec<_>>())
    })
    .await?;
    Ok(Json(json!(list)))
}

/// The elevation `id`, when `asker` may see it (else 404, as if it weren't there).
fn visible(a: &Access, asker: &Asker, id: &str) -> Result<Approval> {
    let gone = || Error::NotFound(format!("no elevation {id}"));
    let found = a.store.approval(id).map_err(|_| gone())?;
    if found.method != ELEVATE {
        return Err(gone());
    }
    let ok = match asker {
        Asker::Operator(_) => true,
        Asker::Session(u, _) => a.sees_elevation(&found, u)?,
        Asker::Token(u, _) => found.grant_id == session_of(u),
    };
    if ok { Ok(found) } else { Err(gone()) }
}

pub(crate) async fn get_one(State(a): S, ext: Extensions, Path(id): Path<String>) -> Result<Json<Value>> {
    let asker = asker(&a, &ext)?;
    Ok(Json(
        blocking(a, move |a| {
            let found = visible(a, &asker, &id)?;
            let row = a.store.elevation_row(&id)?;
            Ok(a.elevation_view(&found, row.as_ref()))
        })
        .await?,
    ))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct EndBody {
    why: Option<String>,
}

/// `DELETE /v1/access/elevations/{id}`: end it early (or withdraw an ask): its requester (a session
/// or a token of theirs: ending only narrows), anyone who could decide it, a standing admin of
/// its project, or the operator.
pub(crate) async fn end(State(a): S, ext: Extensions, Path(id): Path<String>, body: axum::body::Bytes) -> Result<StatusCode> {
    let asker = asker(&a, &ext)?;
    let b: EndBody = if body.iter().all(u8::is_ascii_whitespace) { EndBody::default() } else { serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))? };
    let why = b.why.map(|w| w.trim().chars().take(500).collect::<String>()).filter(|w| !w.is_empty());
    blocking(a, move |a| {
        let found = visible(a, &asker, &id)?;
        let by = match &asker {
            Asker::Operator(by) => by.clone(),
            Asker::Session(u, _) | Asker::Token(u, _) => u.clone(),
        };
        let mine = found.grant_id == session_of(&by) || matches!(asker, Asker::Operator(_));
        if matches!(found.state.as_str(), "pending" | "unconfirmed") {
            // Withdrawn by its requester, the operator, or someone who may decide it.
            if !mine && !a.may_approve_elevation(&found, &by)? {
                return Err(Error::NotFound(format!("no elevation {id}")));
            }
            if a.store.withdraw_elevation(&id, &by, why.as_deref())? {
                a.elevation_audit("elevation.deny", &a.store.approval(&id)?, None, &by, why.as_deref().or(Some("withdrawn")));
                return Ok(());
            }
        } else if !mine && !a.standing_admin_of(&found, &by) {
            // A live one is ended by its requester, a standing admin of its project, or the operator.
            return Err(Error::Code(403, "forbidden", format!("elevation {id} is ended by its requester, a standing admin of its project, or the operator")));
        }
        match a.store.end_elevation(&id, &by, why.as_deref())? {
            Some(row) => {
                a.elevation_audit("elevation.end", &a.store.approval(&id)?, Some(&row), &by, why.as_deref());
                a.tell_elevations();
                Ok(())
            }
            None => Err(Error::Code(409, "ended", format!("elevation {id} isn't active"))),
        }
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/access/elevations/{id}/confirm`: the person confirms their token's ask, in their own
/// session (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`): it's `pending` from now, and its approvers are
/// mailed. A token (theirs or the operator's) is refused at the gate; the operator here.
pub(crate) async fn confirm(State(a): S, ext: Extensions, Path(id): Path<String>) -> Result<Json<Value>> {
    let user = match asker(&a, &ext)? {
        Asker::Session(u, _) => u,
        _ => return Err(Error::Forbidden("confirming an elevation your token asked for takes your own session (the dashboard), never a token".into())),
    };
    Ok(Json(
        blocking(a, move |a| {
            let Some(found) = a.store.confirm_elevation(&id, &user)? else {
                // Not theirs (as a missing one), or past its 15 minutes, or confirmed already.
                return match a.store.approval(&id) {
                    Ok(x) if x.method == ELEVATE && x.grant_id == session_of(&user) => Err(Error::Code(409, "not_unconfirmed", format!("elevation {id} is {}: only an unconfirmed ask is confirmed", x.state))),
                    _ => Err(Error::NotFound(format!("no elevation {id}"))),
                };
            };
            a.elevation_audit("elevation.confirm", &found, None, &user, None);
            a.mail_approvers(&found);
            Ok(a.elevation_view(&found, None))
        })
        .await?,
    ))
}
