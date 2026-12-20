//! Who a request is (docs/secrets.md, "Access"): a roll-access grant (`rlt_…` tokens, OAuth
//! connections, workload identities' logins), a signed-in person, or the operator. Looked up on
//! every request, never cached.

use crate::access::{Action, Caller, Scope};
use crate::reveal_requests::{Lasting, Trust};
use crate::{Error, Result, Secrets, names};
use code_sql::OptionalExtension;
use std::sync::Arc;

/// A rule's environments, folders and actions, checked: at least one action, real slugs and
/// folders, and never more than `caller` has; and the lasting approvals it used, for the
/// identity's write to record.
pub(crate) type Scoped = (Option<Vec<String>>, Option<Vec<String>>, Vec<Action>, crate::lasting::Lasted);

/// A rule for workload identity `name`, checked: at least one action, real slugs and folders, never
/// more than `caller` has; and a rule that reveals where approved reveals are asked needs lasting
/// access for exactly it and who may log in as it (`trust`, [`identity_lasting`]).
pub(crate) fn scope(project: &str, name: &str, environments: Option<Vec<String>>, paths: Option<Vec<String>>, actions: Vec<Action>, trust: &Trust, caller: &Caller) -> Result<Scoped> {
    if actions.is_empty() {
        return Err(Error::BadRequest("at least one action".into()));
    }
    let mut actions = actions;
    actions.sort();
    actions.dedup();
    let paths = paths.map(|ps| ps.iter().map(|p| names::path(p)).collect::<Result<Vec<_>>>()).transpose()?;
    if let Some(envs) = &environments {
        for e in envs {
            names::slug(e)?;
        }
    }
    for a in &actions {
        match &environments {
            Some(envs) => {
                for e in envs {
                    caller.need_ungated(*a, &Scope::env(project, e))?;
                }
            }
            None => caller.need_ungated(*a, &Scope::project(project))?,
        }
    }
    let lasted = identity_lasting(project, name, &environments, &paths, &actions, trust, caller)?;
    Ok((environments, paths, actions, lasted))
}

/// A workload identity's rule as lasting access to `environment`: its name, folders and actions,
/// and who may log in as it.
pub(crate) fn identity_definition(name: &str, environment: &str, paths: &Option<Vec<String>>, actions: &[Action], trust: Trust) -> Lasting {
    let to = actions.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ");
    Lasting::new("identity", name, environment, paths.clone().unwrap_or_else(|| vec!["/".into()]), None, to).trusting(trust)
}

/// An identity that logs gateway `gateway` (its id) in is one more way to log in as that gateway,
/// which relays the project's credentials as its maker: lasting access in every environment that
/// asks, as adding the gateway is (gateways.rs), for exactly who may log in as it (`trust`). Asked
/// when it's made, enabled again or given new keys, and for each machine bootstrapped as it.
pub(crate) fn gateway_identity_definition(name: &str, environment: &str, gateway: &str, trust: Trust) -> Lasting {
    Lasting::new("identity", name, environment, ["/".to_string()], None, format!("log in gateway {gateway}, relaying")).trusting(trust)
}

pub(crate) fn gateway_identity_lasting(project: &str, name: &str, gateway: &str, trust: &Trust, what: &str, caller: &Caller) -> Result<crate::lasting::Lasted> {
    caller.need_lasting(&Scope::project(project), what, gateway_identity_definition(name, "", gateway, trust.clone()))
}

/// A workload identity's rule that reveals is lasting access ([`Caller::need_lasting`]): in each
/// environment it names (none: every one) that asks for approved reveals, it needs an approval for
/// exactly this rule, its folders and actions included, and exactly who may log in as it
/// (`trust`): changing that later (its keys) asks again. A look approval never pays for it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn identity_lasting(project: &str, name: &str, environments: &Option<Vec<String>>, paths: &Option<Vec<String>>, actions: &[Action], trust: &Trust, caller: &Caller) -> Result<crate::lasting::Lasted> {
    if !actions.contains(&Action::Reveal) {
        return Ok(Default::default());
    }
    lasting_in(project, environments, "giving a workload identity reveal", identity_definition(name, "", paths, actions, trust.clone()), caller)
}

/// `l` asked in each of `environments` (none: every one of the project's) that asks for approved
/// reveals, each its own approval.
pub(crate) fn lasting_in(project: &str, environments: &Option<Vec<String>>, what: &str, l: Lasting, caller: &Caller) -> Result<crate::lasting::Lasted> {
    match environments {
        Some(envs) => {
            let mut lasted = crate::lasting::Lasted::default();
            for e in envs {
                lasted.extend(caller.need_lasting(&Scope::env(project, e), what, l.clone())?);
            }
            Ok(lasted)
        }
        None => caller.need_lasting(&Scope::project(project), what, l),
    }
}

/// Client addresses checked and written as CIDRs (an address alone is its /32 or /128); at most 20.
pub(crate) fn allowed(list: Option<Vec<String>>) -> Result<Option<Vec<String>>> {
    let Some(list) = list else { return Ok(None) };
    if list.is_empty() || list.len() > 20 {
        return Err(Error::BadRequest("allowed_ips lists 1–20 addresses or CIDRs (leave it out for any)".into()));
    }
    list.iter()
        .map(|a| {
            let a = a.trim();
            a.parse::<ipnet::IpNet>().or_else(|_| a.parse::<std::net::IpAddr>().map(ipnet::IpNet::from)).map(|n| n.trunc().to_string()).map_err(|_| Error::BadRequest(format!("{a} isn't an address or a CIDR")))
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

/// Whether `ip` is in `list` (no address known: not allowed).
pub(crate) fn ip_allowed(list: &[String], ip: Option<&str>) -> bool {
    let Some(ip) = ip.and_then(|i| i.parse::<std::net::IpAddr>().ok()) else { return false };
    list.iter().filter_map(|n| n.parse::<ipnet::IpNet>().ok()).any(|n| n.contains(&ip))
}

/// Who made something, in the end ([`Secrets::maker`]).
pub(crate) enum Origin {
    /// A person (`usr_…`): it acts while they can sign in and reach the project.
    Person(String),
    /// The operator (or a token of theirs).
    Operator,
    /// A link of the chain is gone.
    Gone,
}

impl Secrets {
    /// Who a request is: a roll-access grant (as its person, when it's one's own token), a
    /// signed-in person, or the operator (or anyone when rolld has no operator token).
    pub fn caller(&self, parts: &axum::http::request::Parts) -> Result<Caller> {
        let mut caller = self.caller_of(roll_auth::Operator::on(&parts.extensions), parts.extensions.get::<roll_auth::SignedIn>(), roll_auth::Grant::on(&parts.extensions))?;
        caller.ip = self.client_ip(parts);
        if parts.extensions.get::<crate::access::ThroughMcp>().is_some() {
            caller = caller.through_mcp();
        }
        // Only with a grant: the gate sets it beside the grant whose request an approval let through.
        if roll_auth::Grant::on(&parts.extensions).is_some() {
            caller.approval = roll_auth::Approved::on(&parts.extensions).map(crate::access::approval);
        }
        Ok(caller)
    }

    /// Who someone is from what rolld's gate put on their request: a roll-access grant (a person's
    /// own acting as them), a signed-in person (an admin is the operator), or the operator (or
    /// anyone when rolld has no operator token). Another product asking on someone's behalf (roll
    /// apps' `may_reveal`) gets the same answer a request to secrets would.
    pub fn caller_of(&self, operator: bool, user: Option<&roll_auth::SignedIn>, grant: Option<&roll_auth::Grant>) -> Result<Caller> {
        // A roll-access grant first: the gate may put the operator marker beside it, narrowed by
        // its rules, so the marker alone would read as everything.
        if let Some(g) = grant {
            let grants = self.grant_grants(g)?;
            // A person's session (docs/members.md): the person, by their memberships' rules.
            // Its freshness is the session's, as the gate resolved it with this request.
            if g.kind == roll_auth::GrantKind::Session {
                let fresh_until = user.map_or(0, |u| u.fresh_until);
                let user = g.user.as_deref().or(user.map(|u| u.user.as_str())).unwrap_or_default();
                return Ok(Caller::person(user, grants).with_step_up(fresh_until, self.needs_step_up()).with_reveal_gate(self.reveal_gate(user, user)));
            }
            // A workload token an identity's login got is that identity in the audit log, and
            // reads as one: never past a freeze, whatever its rules.
            return Ok(match self.login_of(&g.id)? {
                Some(identity) => Caller::acting(format!("identity:{identity}"), grants).login(&g.id),
                // A connection its person signed in themselves (the consent screen, a device
                // code they approved) is them for personal values too. A token they made
                // (`rlt_…`), a machine client's, or an app their company's identity provider
                // signed in for them is theirs, but never a person: nobody consented to it.
                // A person's own token (one they made, `roll login`'s connection) reveals as they
                // do: where reveals wait on an approval, theirs does.
                None => {
                    let token = Caller::token(&g.id, grants).of_person(g.user.as_deref()).signed_in_by(g.user.as_deref().filter(|_| g.consented));
                    match g.user.as_deref().filter(|u| crate::access::is_person(u)) {
                        Some(person) => token.with_reveal_gate(self.reveal_gate(person, &format!("token:{}", g.id))),
                        None => token,
                    }
                }
            });
        }
        // A signed-in person without a grant beside them (an in-process call on their behalf): their
        // session's grant as roll-access builds it now. An admin's session is the operator, as their
        // token would be, but what it makes is theirs (`Caller::maker`): it acts only while they're
        // still an admin or a member who may.
        if let Some(u) = user {
            return Ok(self.person_caller(&u.user, u.admin)?.with_step_up(u.fresh_until, self.needs_step_up()).with_reveal_gate(self.reveal_gate(&u.user, &u.user)));
        }
        if self.open || operator {
            return Ok(Caller::operator());
        }
        Err(Error::Unauthorized("roll secrets needs the operator token, a roll token (rlt_…) or a session".into()))
    }

    /// What a roll-access grant may do here: its rules, and a person's own token only within their
    /// session's grant, whatever its rules name (it acts as them). An admin's reaches what its rules
    /// say, as the admin's session does.
    pub(crate) fn grant_grants(&self, g: &roll_auth::Grant) -> Result<Arc<dyn crate::access::Grants>> {
        self.grant_grants_as(g, false)
    }

    /// As [`Secrets::grant_grants`]; `standing`: a person's token within their standing rules only
    /// (D16: a token's review counts as an admin's only while its person is one, unelevated).
    pub(crate) fn grant_grants_as(&self, g: &roll_auth::Grant, standing: bool) -> Result<Arc<dyn crate::access::Grants>> {
        let grant = crate::access::GrantGrants(g.clone(), self.protected());
        Ok(match (&g.user, g.kind) {
            (_, roll_auth::GrantKind::Session) => Arc::new(grant),
            (Some(user), _) if !self.person(user)?.is_some_and(|p| p.admin) => {
                // D19: within their live elevations only for `roll login`'s connection (roll-access
                // decides which: `Grants::try_within`), their standing rules for any other token.
                let session = if standing { self.standing_grants_now(user)? } else { self.within_grants_now(g, user)? };
                Arc::new(crate::access::Within(grant, session))
            }
            _ => Arc::new(grant),
        })
    }

    /// `user`'s session grant now: their memberships' roles (docs/members.md), as roll-access builds
    /// it. Nothing when there's none to ask (no grants here, or they can't sign in), and nothing
    /// when roll-access couldn't tell: for showing what someone reaches. Whatever decides
    /// something that lasts asks [`Secrets::session_grants_now`].
    pub(crate) fn session_grants(&self, user: &str) -> crate::access::GrantGrants {
        self.session_grants_now(user).unwrap_or_else(|_| self.no_session(user))
    }

    /// As [`Secrets::session_grants`], with a lookup that failed as an error (500, logged): a
    /// roll-access read that didn't answer for a moment is never "they reach nothing", which
    /// would end what they made (a secret request, a share) for good.
    pub(crate) fn session_grants_now(&self, user: &str) -> Result<crate::access::GrantGrants> {
        let found = match &self.grants {
            Some(g) => g.try_session(user).map_err(|e| Error::Internal(format!("looking up a person's session grant: {e}")))?,
            None => None,
        };
        Ok(found.map_or_else(|| self.no_session(user), |g| crate::access::GrantGrants(g, self.protected())))
    }

    /// As [`Secrets::session_grants_now`], with `user`'s standing rules only: never a time-boxed
    /// elevation (docs/members-v1-1.md, D16), for what decides for others.
    pub(crate) fn standing_grants_now(&self, user: &str) -> Result<crate::access::GrantGrants> {
        let found = match &self.grants {
            Some(g) => g.try_standing(user).map_err(|e| Error::Internal(format!("looking up a person's session grant: {e}")))?,
            None => None,
        };
        Ok(found.map_or_else(|| self.no_session(user), |g| crate::access::GrantGrants(g, self.protected())))
    }

    /// Whether `caller` may `action` at `at` on its person's standing rules too (D16): an
    /// elevation does the work, and never decides for others (a bypass, a review's standing,
    /// seeing decoys). The operator and roll's admin accounts aren't elevated; anyone else's
    /// session, or a token of theirs, is checked against their roles alone.
    pub(crate) fn standing_allows(&self, caller: &Caller, action: Action, at: &Scope<'_>) -> Result<bool> {
        Ok(caller.allows(action, at) && self.standing_caller(caller)?.allows(action, at))
    }

    /// The approval whose end ends what `caller` is issued at `at` (docs/members-v1-1.md, "Ending"),
    /// decided per check: the gate's (`Caller::approval`, when it has an end and isn't one of the
    /// person's elevations: a token's remembered rule), else, when only a live time-boxed elevation
    /// of the caller's person lets them `action` there (their standing rules don't), the
    /// latest-ending one whose rules reach `at`, whichever let the request itself through. A reference into production read
    /// from development is clamped by the elevation production needed, not by the request's own.
    /// An elevation lookup that fails is an error: never issued as if nothing ended it.
    pub(crate) fn approval_for(&self, caller: &Caller, action: Action, at: &Scope<'_>) -> Result<Option<crate::access::Approval>> {
        let own = caller.approval.as_ref().filter(|a| a.until.is_some());
        let (Some(person), Some(grants)) = (caller.person_behind().map(str::to_string), &self.grants) else { return Ok(own.cloned()) };
        let live = grants.try_elevations(&person).map_err(|e| Error::Internal(format!("looking up a person's elevations: {e}")))?;
        // The request's own approval when it isn't one of the person's elevations (a token's
        // remembered rule): it let this request through. An elevation counts only where its rules
        // reach `at` (59th review, item 2): never another environment's, which may end later.
        if let Some(a) = own.filter(|a| !live.iter().any(|e| e.approval == a.id)) {
            return Ok(Some(a.clone()));
        }
        if self.standing_allows(caller, action, at)? {
            return Ok(None);
        }
        let allows = |rules: &[roll_auth::scope::Rule]| {
            let g = roll_auth::Grant { id: "elevation".into(), name: "elevation".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(roll_auth::scope::Scope(rules.to_vec())), user: Some(person.as_str().into()), ask_otherwise: false, consented: false };
            crate::access::Grants::allows(&crate::access::GrantGrants(g, self.protected()), action, at)
        };
        Ok(live.into_iter().filter(|e| allows(&e.rules)).max_by_key(|e| e.until).map(|e| crate::access::Approval { id: e.approval, by: e.by, until: Some(e.until) }))
    }

    /// `caller` with its person's standing rules only (D16): a person's session as their roles
    /// alone, a token of theirs within those. Anyone else (the operator, an admin account, a
    /// token with no person, a runtime) as it is.
    pub(crate) fn standing_caller(&self, caller: &Caller) -> Result<Caller> {
        let mut standing = caller.clone();
        if crate::access::is_person(&caller.principal) {
            if !self.person(&caller.principal)?.is_some_and(|p| p.admin) {
                standing.grants = Arc::new(self.standing_grants_now(&caller.principal)?);
            }
        } else if let (Some(id), Some(_)) = (caller.principal.strip_prefix("token:"), caller.maker.as_deref()) {
            standing.grants = match self.grant_now(id)? {
                Some(g) => self.grant_grants_as(&g, true)?,
                // Gone since the request began: nothing.
                None => Arc::new(self.no_session(id)),
            };
        }
        Ok(standing)
    }

    /// The session grant person `user`'s token `g` acts within now (D19, `Grants::try_within`).
    fn within_grants_now(&self, g: &roll_auth::Grant, user: &str) -> Result<crate::access::GrantGrants> {
        let found = match &self.grants {
            Some(gs) => gs.try_within(g).map_err(|e| Error::Internal(format!("looking up a person's session grant: {e}")))?,
            None => None,
        };
        Ok(found.map_or_else(|| self.no_session(user), |g| crate::access::GrantGrants(g, self.protected())))
    }

    /// The session grant of someone who reaches nothing.
    fn no_session(&self, user: &str) -> crate::access::GrantGrants {
        let g = roll_auth::Grant { id: format!("session:{user}").into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(roll_auth::scope::Scope(vec![])), user: Some(user.into()), ask_otherwise: false, consented: false };
        crate::access::GrantGrants(g, self.protected())
    }

    /// roll-access's grant `id` as it is now: `Ok(None)` once it's gone (revoked, expired, its
    /// person unable to sign in) or there's no roll-access here, an error (500, logged) when it
    /// couldn't be looked up, as [`Secrets::session_grants_now`].
    pub(crate) fn grant_now(&self, id: &str) -> Result<Option<roll_auth::Grant>> {
        match &self.grants {
            Some(g) => g.try_grant(id).map_err(|e| Error::Internal(format!("looking up a token: {e}"))),
            None => Ok(None),
        }
    }

    /// Which environments ask a person's session for a recent proof (docs/secrets.md, "Step-up"):
    /// a protected one whose protection says `step_up`, or every protected one under roll secrets'
    /// policy's `step_up_protected`. `None` asks about any of the project's. Read on every check,
    /// never cached; a lookup that fails counts as asking (the refusal says to confirm, which is
    /// never a value).
    pub(crate) fn needs_step_up(&self) -> crate::access::NeedsStepUp {
        let db = self.db.clone();
        Arc::new(move |project, env| {
            db.read(|c| {
                let floor = crate::guardrails::read(c)?.step_up_protected;
                let found = match env {
                    Some(e) => c
                        .query_row("SELECT protected, COALESCE(step_up, 0) FROM environments WHERE project_id = ? AND slug = ?", [project, e], |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)? != 0)))
                        .optional()?
                        .is_some_and(|(protected, own)| protected && (own || floor)),
                    None => c
                        .query_row("SELECT 1 FROM environments WHERE project_id = ? AND protected = 1 AND (COALESCE(step_up, 0) = 1 OR ? = 1) LIMIT 1", code_sql::params![project, floor as i64], |_| Ok(()))
                        .optional()?
                        .is_some(),
                };
                Ok::<_, Error>(found)
            })
            .unwrap_or(true)
        })
    }

    /// Whether a grant with `rules` could reveal anything in an environment that asks a session for
    /// a recent proof ([`Secrets::needs_step_up`]): roll-access asks before a session makes or
    /// changes such a grant (`Access::step_up_for`). Each rule is asked alone over the whole of each
    /// such environment (its folders, keys and hours left out, a deny elsewhere ignored), and only
    /// an `allow` counts: an `ask` puts each use to a person, whose approval there takes a fresh
    /// second factor (docs/permissions.md). A lookup that fails counts as reaching one.
    pub fn step_up_reached(&self, rules: &roll_auth::scope::Scope) -> bool {
        use roll_auth::scope;
        let reveals: Vec<scope::Rule> = rules
            .0
            .iter()
            .filter(|r| (r.product == "secrets" || r.product == "*") && !r.unprotected)
            .map(|r| scope::Rule { paths: None, keys: None, hours: None, quota: None, ..r.clone() })
            .collect();
        if reveals.is_empty() {
            return false;
        }
        let envs = self.db.read(|c| {
            let floor = crate::guardrails::read(c)?.step_up_protected;
            Ok::<_, Error>(c.query(
                "SELECT project_id, slug FROM environments WHERE protected = 1 AND forgotten_at IS NULL AND (COALESCE(step_up, 0) = 1 OR ? = 1)",
                code_sql::params![floor as i64],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?)
        });
        let Ok(envs) = envs else { return true };
        envs.iter().any(|(project, env)| {
            let at = scope::Target::One(scope::Resource { product: "secrets".into(), id: Some(project.clone()), project: Some(project.clone()), environment: Some(env.clone()), protected: Some(true), ..Default::default() });
            reveals.iter().any(|r| scope::Scope(vec![r.clone()]).outcome(&at, scope::Action::Reveal) == scope::Outcome::Allow)
        })
    }

    /// Which environments are protected (a protection policy), for rules that leave them out.
    pub(crate) fn protected(&self) -> crate::access::Protected {
        let db = self.db.clone();
        crate::access::Protected::of(move |project, env| {
            db.read(|c| c.query_row("SELECT protected FROM environments WHERE project_id = ? AND slug = ?", [project, env], |r| r.get::<_, i64>(0)).optional()).ok().flatten().map(|p| p != 0)
        })
    }

    /// The client's address: as rolld's gate saw it (`roll_auth::ClientIp`, which requests made on
    /// a caller's behalf, such as MCP's, carry on), else the peer's, or behind a proxy rolld trusts
    /// the last X-Forwarded-For entry: the one that proxy appended. Entries before it are the
    /// client's own to write (ALB, Cloudflare and nginx append to what the client sent), so a pinned
    /// address or a read alert never takes them.
    pub(crate) fn client_ip(&self, parts: &axum::http::request::Parts) -> Option<String> {
        if let Some(roll_auth::ClientIp(ip)) = parts.extensions.get::<roll_auth::ClientIp>() {
            return Some(ip.to_string());
        }
        let forwarded = || {
            parts.headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next()).map(|s| s.trim().chars().take(64).collect::<String>()).filter(|s| !s.is_empty())
        };
        let peer = || parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string());
        if self.trust_forwarded_for { forwarded().or_else(peer) } else { peer() }
    }

    /// `person` as their own request would be now ([`Secrets::person_caller`]), for something roll
    /// does for them with no session behind it (roll apps binding a reference they set before roll
    /// apps bound references): not a session, so step-up never asks it (`Caller::need_fresh`).
    pub fn person_now(&self, person: &roll_auth::SignedIn) -> Result<Caller> {
        self.person_caller(&person.user, person.admin)
    }

    /// A person as a caller: an admin is the operator (with them as its maker); anyone else, their
    /// session's grant now (their memberships' roles), named by their user id.
    pub(crate) fn person_caller(&self, user: &str, admin: bool) -> Result<Caller> {
        if admin {
            return Ok(Caller::admin(user));
        }
        Ok(Caller::person(user, Arc::new(self.session_grants_now(user)?)))
    }

    /// `user`'s account as it is now: `None` once it's gone or disabled (or nothing tells).
    pub(crate) fn person(&self, user: &str) -> Result<Option<crate::access::Person>> {
        match &self.people {
            Some(p) => p.person(user).map_err(|e| Error::Internal(format!("looking up a person's account: {e}"))),
            None => Ok(None),
        }
    }

    /// Whether `project`'s secrets may reach repository `repo` (`owner/name`) through roll code
    /// (its checks and previews, leak blockers, missing-key notices): the workspace's one rule
    /// ([`roll_workspace::Workspace::trusts`]).
    pub fn counts_for_repo(&self, project: &str, repo: &str) -> bool {
        self.workspace.get(roll_workspace::Scope::All, project).is_ok_and(|p| self.workspace.trusts(&p, roll_workspace::Kind::Repo, repo))
    }

    /// Whether what `by` made (an identity, a backup schedule, a gateway, an ACME binding) may still
    /// do each of `needs` (the action and the scope the made thing exercises, nothing broader):
    /// walked back to whoever made the first link of the chain. A person must still be able to sign
    /// in and their session's grant must allow every one of them now (an admin account always, the
    /// operator always). Asked on every use, so removing or demoting someone stops what they made,
    /// or narrows it, at once.
    pub(crate) fn maker_reaches(&self, by: &str, needs: &[(Action, Scope<'_>)]) -> Result<bool> {
        self.maker_reaches_as(by, needs, false)
    }

    /// As [`Secrets::maker_reaches`], on the person's standing rules alone (D16): for what a
    /// standing admin decided for others, which an elevation of theirs never keeps alive.
    pub(crate) fn maker_stands(&self, by: &str, needs: &[(Action, Scope<'_>)]) -> Result<bool> {
        self.maker_reaches_as(by, needs, true)
    }

    fn maker_reaches_as(&self, by: &str, needs: &[(Action, Scope<'_>)], standing: bool) -> Result<bool> {
        match self.maker(by)? {
            Origin::Gone => Ok(false),
            Origin::Operator => Ok(true),
            Origin::Person(user) => {
                let Some(p) = self.person(&user)? else { return Ok(false) };
                if p.admin {
                    return Ok(true);
                }
                let session = if standing { self.standing_grants_now(&user)? } else { self.session_grants_now(&user)? };
                Ok(!needs.is_empty() && needs.iter().all(|(a, at)| crate::access::Grants::allows(&session, *a, at)))
            }
        }
    }

    /// As [`Secrets::maker_reaches`], for something registered (a rotator, an outside database, a
    /// sink, a notify URL…): a person's token that registered it stands for its person even once
    /// the token has ended (rows from before `Caller::made_by` named the token), so it acts while
    /// that person may, never past them.
    pub(crate) fn registration_reaches(&self, by: &str, needs: &[(Action, Scope<'_>)]) -> Result<bool> {
        if let (Some(id), Some(grants)) = (by.strip_prefix("token:"), &self.grants)
            && let Some(Some(user)) = grants.owner(id)
        {
            return self.maker_reaches(&user, needs);
        }
        self.maker_reaches(by, needs)
    }

    /// `caller` registers another product to hand `slug:path` of `project` on later (roll code's
    /// CI runner on someone's machine receiving it at each start): they may reveal it now, and the
    /// maker to keep is answered (the person, never their token). Every use asks
    /// [`Secrets::registration_reveals`] again.
    pub fn register_reveal(&self, caller: &Caller, project: &str, slug: &str, path: &str) -> Result<String> {
        let at = names::path(path)?;
        caller.need(Action::Reveal, &Scope::at(project, slug, &at))?;
        let by = self.maker_of(caller)?;
        self.registration_reveals(&by, project, slug, &at)?;
        Ok(by)
    }

    /// Whether what `by` registered with [`Secrets::register_reveal`] may still hand `slug:path`
    /// of `project` on: [`Secrets::registration_reaches`] for reveal there, as they are now. A no
    /// is `MakerUnreachable`.
    pub fn registration_reveals(&self, by: &str, project: &str, slug: &str, path: &str) -> Result<()> {
        let at = names::path(path)?;
        if self.registration_reaches(by, &[(Action::Reveal, Scope::at(project, slug, &at))])? {
            return Ok(());
        }
        let place = if at == "/" { slug.to_string() } else { format!("{slug}:{at}") };
        Err(Error::MakerUnreachable(format!("{by}, who registered it, may no longer reveal {place} or can no longer sign in")))
    }

    /// The exports (`(env_id, path, to_project)`) matching `filter` whose maker may no longer manage
    /// the folder they share, on their standing rules (D16: sharing decides who reads it, so an
    /// elevation never keeps one alive, nor brings one back on a later elevation): they count for
    /// nothing (`crate::exports::exported`). An export is bound to whoever made it (a person, a
    /// token with no person until it ends), checked on every read that crosses it.
    pub(crate) fn dead_exports(&self, filter: &str, arg: &str) -> Result<crate::exports::Dead> {
        let rows: Vec<(String, String, String, String, String, String)> = self.db.read(|c| {
            c.query(
                &format!("SELECT x.env_id, x.path, x.to_project, x.created_by, e.project_id, e.slug FROM exports x JOIN environments e ON e.id = x.env_id WHERE {filter}"),
                [arg],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
        })?;
        let mut dead = crate::exports::Dead { uses: Some(self.lasting_uses_handle()), ..Default::default() };
        let now = self.db.now_ms()?;
        for (env, path, to, by, project, slug) in rows {
            // Its lasting approval ended (lasting.rs): it counts for nothing until it's renewed.
            let lapsed = self.db.read(|c| crate::lasting::lapsed(c, "export", &crate::lasting::export_id(&to, &path), Some(&env), now))?.is_some();
            if lapsed || !self.maker_stands(&by, &[(Action::Admin, Scope::at(&project, &slug, &path))])? {
                dead.exports.insert((env, path, to));
            }
        }
        Ok(dead)
    }

    /// What counts for nothing on a read of `project`: [`Secrets::dead_exports`] into it, and its
    /// protected folders' imports whose maker (`imports.created_by`, a standing admin there when
    /// they set them: `Secrets::set_imports`) isn't one now, on their standing rules (D16): an
    /// admin removed or demoted, or an account that can't sign in, ends what they chose at once.
    /// Imports set where nobody had to decide them (no maker) count as they are.
    pub(crate) fn dead(&self, project: &str) -> Result<crate::exports::Dead> {
        let mut dead = self.dead_exports("x.to_project = ?", project)?;
        let rows: Vec<(String, String, String, String)> = self.db.read(|c| {
            c.query(
                "SELECT DISTINCT i.env_id, i.path, i.created_by, e.slug FROM imports i JOIN environments e ON e.id = i.env_id WHERE e.project_id = ? AND i.created_by IS NOT NULL",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        for (env, path, by, slug) in rows {
            if !self.maker_stands(&by, &[(Action::Admin, Scope::at(project, &slug, &path))])? {
                dead.imports.insert((env, path));
            }
        }
        Ok(dead)
    }

    /// The provider of `kind`, for `ref`: when `ref` is a project's own record (a rotator, an outside
    /// database, …), only while whoever registered it may still manage the project, as they are
    /// now. A removed or demoted admin's rotator stops choosing values at once. Revoking what one
    /// issued doesn't come through here: ending a credential is always allowed.
    pub(crate) fn provider_for(&self, kind: &str, r#ref: &str) -> Result<&Arc<dyn crate::links::LinkProvider>> {
        let p = self.links.get(kind)?;
        if let Some((project, by)) = p.maker(r#ref)
            && !self.registration_reaches(&by, &[(Action::Admin, Scope::whole(&project))])?
        {
            return Err(Error::Link(format!("{kind} {ref} was registered by {by}, who may no longer manage project {project}: an admin of it registers it again", ref = r#ref)));
        }
        if let Some((kind, r)) = p.through(r#ref) {
            self.provider_for(&kind, &r)?;
        }
        Ok(p)
    }

    /// Who to record as the maker of something that acts later as `caller` (a sync, an identity,
    /// a product's reference): the person behind an admin's session or a person's own token, else
    /// the principal. A workload identity's login is refused (400): nothing it made could act once
    /// its token ends.
    pub(crate) fn maker_of(&self, caller: &Caller) -> Result<String> {
        let by = caller.made_by();
        if by.starts_with("identity:") {
            return Err(Error::BadRequest(format!("{by} is a workload identity's login: what acts later as its maker is made by a person, a token or the operator")));
        }
        Ok(by.to_string())
    }

    /// Who may replace a registration's credential (a SaaS rotator's, a public certificate's DNS
    /// token, a rotator's endpoint, an outside database's admin URL, an AWS role's ARN or trust): as [`Secrets::maker_of`], since the new credential makes them
    /// its maker. Asked before the credential is checked with its vendor; a workload identity's
    /// login is refused (400).
    pub(crate) fn replacer(&self, caller: &Caller) -> Result<Replacer> {
        self.maker_of(caller).map(Replacer).map_err(|_| {
            Error::BadRequest(format!("a registration's credential is replaced by a person, a token or the operator: {} is a workload identity's login, and the registration would act as it once its token ends", caller.made_by()))
        })
    }

    /// What `by` (a maker as [`Secrets::maker_of`] recorded it: `operator`, a person's `usr_…`,
    /// `token:…`) may do now, named `name` in the audit log, not a runtime: the operator
    /// everything; a person while their account can sign in (an admin only while they still are
    /// one, else their memberships' roles now); a roll-access grant while it lives (a person's
    /// within their session). Anything else, or a maker that's gone, is `Forbidden`; a lookup that
    /// failed is an error of its own (500), never "gone". Looked up on every use, never cached.
    pub(crate) fn maker_caller(&self, by: &str, name: &str) -> Result<Caller> {
        let gone = || Error::Forbidden(format!("{by} made this and can't reach secrets any more"));
        let mut c = if by == "operator" {
            Caller::operator()
        } else if crate::access::is_person(by) {
            let person = self.person(by)?.ok_or_else(gone)?;
            self.person_caller(by, person.admin)?
        } else {
            let token = by.strip_prefix("token:").ok_or_else(gone)?;
            let g = self.grant_now(token)?.ok_or_else(gone)?;
            Caller::token(&g.id, self.grant_grants(&g)?)
        };
        // As something roll runs for them (`Caller::acting_as`): never past a freeze, whoever chose it.
        c = c.acting_as(name.to_string());
        c.maker = Some(by.to_string());
        Ok(c)
    }

    /// Whether what `by` made (a share, a secret request, a lease) is `caller`'s own to end: made by
    /// the caller itself, or by the person behind it ([`Caller::person_behind`]) through any of
    /// their ways in ([`Secrets::made_by`], a gone token included). A share `roll secrets share`
    /// made through `roll login` is theirs in the dashboard too, and after `roll logout`. A caller
    /// with no person counts only as itself.
    pub(crate) fn yours(&self, by: &str, caller: &Caller) -> Result<bool> {
        if by == caller.did() {
            return Ok(true);
        }
        match caller.person_behind() {
            Some(person) => self.made_by(by, person),
            None => Ok(false),
        }
    }

    /// Who made `by` in the end: an identity's maker, a token's person (a roll-access grant made by
    /// someone acts as them), up the chain. A token that's gone (revoked, expired, its person
    /// unable to sign in) or an identity that's gone ends it.
    pub(crate) fn maker(&self, by: &str) -> Result<Origin> {
        let mut by = by.to_string();
        for _ in 0..16 {
            if crate::access::is_person(&by) {
                return Ok(Origin::Person(by));
            }
            let parent: Option<String> = if let Some(id) = by.strip_prefix("token:") {
                match &self.grants {
                    // roll-access as it answers now: a person's token continues with them.
                    Some(_) => match self.grant_now(id)? {
                        None => return Ok(Origin::Gone),
                        Some(g) => match &g.user {
                            Some(user) => Some(user.to_string()),
                            None => return Ok(Origin::Operator),
                        },
                    },
                    None => return Ok(Origin::Operator),
                }
            } else if let Some(i) = by.strip_prefix("identity:") {
                self.db.read(|c| c.query_row("SELECT created_by FROM identities WHERE id = ?", [i], |r| r.get::<_, String>(0)).optional())?
            } else {
                return Ok(Origin::Operator);
            };
            let Some(parent) = parent else { return Ok(Origin::Gone) };
            by = parent;
        }
        Ok(Origin::Gone)
    }

    /// Who the caller is, for `roll secrets` to find its project, and whether it can own personal
    /// values ([`Caller::owner`]), for the dashboard to offer them.
    pub fn whoami(&self, caller: &Caller) -> serde_json::Value {
        let mut who = serde_json::json!({ "principal": caller.principal, "project": caller.grants.project() });
        who["personal"] = caller.owner().is_some().into();
        who
    }
}

#[cfg(test)]
mod tests {
    use super::{allowed, ip_allowed};

    #[test]
    fn allowed_addresses_are_cidrs_and_match_by_containment() {
        let list = allowed(Some(vec!["203.0.113.7".into(), "10.1.2.3/8".into(), "2001:db8::/32".into()])).unwrap().unwrap();
        assert_eq!(list, ["203.0.113.7/32", "10.0.0.0/8", "2001:db8::/32"]);
        assert!(ip_allowed(&list, Some("10.200.0.1")) && ip_allowed(&list, Some("2001:db8::1")) && ip_allowed(&list, Some("203.0.113.7")));
        assert!(!ip_allowed(&list, Some("203.0.113.8")) && !ip_allowed(&list, None), "no address known: not allowed");
        assert!(allowed(Some(vec!["not-an-ip".into()])).is_err() && allowed(Some(vec![])).is_err());
    }
}

/// Whoever replaces a registration's credential, as [`Secrets::replacer`] allowed them: the only
/// way to [`replace_registration_credential`].
pub(crate) struct Replacer(String);

/// A registration whose credential acts later for whoever registered it, as they are now
/// (`registration_reaches` on its `created_by`).
#[derive(Clone, Copy)]
pub(crate) enum Registration {
    /// `saas_rotators.credential`.
    Saas,
    /// `public_certs.dns_credential`.
    PublicCertDns,
    /// `rotators.url`: the endpoint roll calls is what it trusts.
    RotatorUrl,
    /// `outside_dbs.url`: the admin URL carries the database's admin password.
    OutsideUrl,
    /// `kubernetes_clusters.token`: the service account token roll manages the cluster with.
    KubernetesToken,
    /// `github_apps.private_key`: the App's private key.
    GitHubAppKey,
    /// `snowflake_accounts.admin_key`: the admin user's private key.
    SnowflakeKey,
    /// `atlas_projects.client_secret`: the service account's secret.
    AtlasSecret,
    /// `directories.bind_password`: the bind account's password.
    DirectoryPassword,
}

/// Write a registration's new (sealed) credential and make `by` its maker in the same statement: a
/// new credential is the registration made anew, so it acts at its replacer's rights from then on,
/// never at the old maker's (docs/secrets.md, "a registration stores the person, never their
/// token"). A name or expiry change doesn't come through here and keeps the maker. Answers the
/// audit note ("; its maker moved from … to …"), empty when the maker stays.
pub(crate) fn replace_registration_credential(c: &code_sql::Conn<'_>, what: Registration, id: &str, sealed: &[u8], by: &Replacer) -> Result<String> {
    let (table, column) = match what {
        Registration::Saas => ("saas_rotators", "credential"),
        Registration::PublicCertDns => ("public_certs", "dns_credential"),
        Registration::RotatorUrl => ("rotators", "url"),
        Registration::OutsideUrl => ("outside_dbs", "url"),
        Registration::KubernetesToken => ("kubernetes_clusters", "token"),
        Registration::GitHubAppKey => ("github_apps", "private_key"),
        Registration::SnowflakeKey => ("snowflake_accounts", "admin_key"),
        Registration::AtlasSecret => ("atlas_projects", "client_secret"),
        Registration::DirectoryPassword => ("directories", "bind_password"),
    };
    c.execute(&format!("UPDATE {table} SET {column} = ? WHERE id = ?"), code_sql::params![sealed, id])?;
    remake(c, table, id, by)
}

/// An AWS role given a new ARN or trust: what roll assumes is what it trusts, so it's the role
/// registered again by `by`, as [`replace_registration_credential`] (a name change keeps the maker).
pub(crate) fn remake_aws_role(c: &code_sql::Conn<'_>, id: &str, by: &Replacer) -> Result<String> {
    remake(c, "aws_roles", id, by)
}

fn remake(c: &code_sql::Conn<'_>, table: &str, id: &str, by: &Replacer) -> Result<String> {
    let old: String = c.query_row(&format!("SELECT created_by FROM {table} WHERE id = ?"), [id], |r| r.get(0))?;
    c.execute(&format!("UPDATE {table} SET created_by = ? WHERE id = ?"), code_sql::params![by.0, id])?;
    Ok(if old == by.0 { String::new() } else { format!("; its maker moved from {old} to {}", by.0) })
}
