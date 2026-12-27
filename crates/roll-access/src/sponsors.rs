//! Sponsors, suspending and access reviews (docs/permissions.md, "Sponsors, suspending and access
//! reviews"), after Entra Agent ID's sponsors and lifecycle workflows and Okta for AI Agents:
//!
//! - a grant no person owns (an operator's token, machine client or connection) names the person
//!   who answers for it, its sponsor; an admin names them (`PUT …/sponsor`);
//! - any grant can be suspended and resumed (`POST …/suspend`, `…/resume`): kept whole, refused
//!   at the gate with 401 `suspended` from its next request, because grants are looked up on every
//!   request;
//! - with the policy's `reviews`, each sponsor confirms theirs every N days (`POST …/confirm`); a
//!   review missed by a quarter of N suspends the grant;
//! - a sponsor offboarded suspends everything they sponsor until an admin names a new sponsor or
//!   resumes it.
//!
//! What a route changes is audited by `api::audit_changes` (a token's call by the gate); what roll
//! does on its own here writes its own audit row.

use crate::api::{Who, actor, blocking, may_touch, who};
use crate::store::{Grant, SUSPENDED_ADMIN, SUSPENDED_OFFBOARDED, SUSPENDED_ORG, SUSPENDED_PERSON, SUSPENDED_REVIEW};
use crate::{Access, Error, Result, mail_name, new_id};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::Extensions;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Access>>;

/// Whether person `user` answers for grant `g`: it's theirs, or they sponsor it.
pub(crate) fn answers_for(user: &str, g: &Grant) -> bool {
    g.user.as_deref() == Some(user) || g.sponsor.as_deref() == Some(user)
}

async fn grant(a: &Arc<Access>, id: &str) -> Result<Grant> {
    let id = id.to_string();
    blocking(a.clone(), move |a| a.store.get(&id)).await
}

fn not_found(id: &str) -> Error {
    Error::NotFound(format!("no token {id}"))
}

fn body<T: serde::de::DeserializeOwned + Default>(b: &[u8]) -> Result<T> {
    if b.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SuspendBody {
    /// Why, for whoever resumes it (at most 300 characters).
    note: Option<String>,
}

/// `POST /v1/access/tokens/{id}/suspend {note?}`: an admin, or a person for a grant they own or
/// sponsor (themselves or with a token of theirs). A token of no person's with `admin` on `access`
/// suspends what it covers, as it may revoke it; that counts as an admin's suspension. An org's
/// owner or admin suspends a grant inside the org (docs/permissions.md, "Org admins").
pub(crate) async fn suspend(State(a): S, ext: Extensions, Path(id): Path<String>, raw: axum::body::Bytes) -> Result<Response> {
    let b: SuspendBody = body(&raw)?;
    let who = who(&a, &ext)?;
    let target = grant(&a, &id).await?;
    let mut org = None;
    let (why, by) = match &who {
        Who::Operator => (SUSPENDED_ADMIN, actor(&ext)),
        Who::User(u) if answers_for(&u.user, &target) => (SUSPENDED_PERSON, u.user.clone()),
        Who::Grant(g) if g.user.as_deref().is_some_and(|u| answers_for(u, &target)) => (SUSPENDED_PERSON, g.id.to_string()),
        Who::Grant(g) if g.user.is_none() => {
            may_touch(&a, g, &target).await?;
            (SUSPENDED_ADMIN, g.id.to_string())
        }
        Who::User(_) | Who::Grant(_) => match crate::api::org_stopper(&a, &who, &id).await? {
            Some((_, o)) => {
                let by = o.by.clone();
                org = Some(o);
                (SUSPENDED_ORG, by)
            }
            None => return Err(not_found(&id)),
        },
    };
    let (by2, id2) = (by.clone(), id.clone());
    let g = blocking(a.clone(), move |a| a.store.suspend(&id2, why, &by2, b.note.as_deref())).await?;
    a.ended_cards(&g);
    a.told_suspended(&g, &by);
    let mut res = Json(json!(g)).into_response();
    if let Some(o) = org {
        res.extensions_mut().insert(o);
    }
    Ok(res)
}

/// `POST /v1/access/tokens/{id}/resume`: it works again from its next request. A person's call,
/// never a token's: an admin resumes any suspension; a person who owns or sponsors it resumes one
/// a person or an org admin made, and its sponsor one a missed review made. An admin's suspension,
/// and one for a sponsor's offboarding, are an admin's to lift. An org admin stops, never resumes
/// (403 for a grant inside their org, 404 for any other).
pub(crate) async fn resume(State(a): S, ext: Extensions, Path(id): Path<String>) -> Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let target = grant(&a, &id).await?;
    let person = match &who {
        Who::Operator => None,
        Who::Grant(_) => return Err(Error::Forbidden("a person resumes a suspended token (its page, or roll token resume), never a token".into())),
        Who::User(u) if answers_for(&u.user, &target) => Some(u.user.clone()),
        Who::User(_) => {
            return Err(match crate::api::org_stopper(&a, &who, &id).await? {
                Some(_) => Error::Forbidden("an org admin stops tokens, never resumes them: its owner or a roll admin does".into()),
                None => not_found(&id),
            });
        }
    };
    let sponsor = target.sponsor.clone();
    let g = blocking(a.clone(), move |a| {
        a.store.resume(&id, |why| match &person {
            None => Ok(()),
            Some(_) if why == SUSPENDED_PERSON || why == SUSPENDED_ORG => Ok(()),
            Some(p) if why == SUSPENDED_REVIEW && sponsor.as_deref() == Some(p.as_str()) => Ok(()),
            Some(_) => Err(Error::Forbidden("an admin suspended it, or its sponsor was offboarded: an admin resumes it".into())),
        })
    })
    .await?;
    Ok(Json(json!(g)))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SponsorBody {
    sponsor: String,
}

/// `PUT /v1/access/tokens/{id}/sponsor {sponsor: "usr_…"}`: an admin names the person who answers
/// for a grant no person owns; they must be able to sign in. Its review's clock starts now, and one
/// suspended for its sponsor's offboarding is resumed. A person's own grant takes none (409).
pub(crate) async fn set_sponsor(State(a): S, ext: Extensions, Path(id): Path<String>, raw: axum::body::Bytes) -> Result<Json<Value>> {
    if !matches!(who(&a, &ext)?, Who::Operator) {
        return Err(Error::Forbidden("only an admin names a token's sponsor".into()));
    }
    let b: SponsorBody = body(&raw)?;
    let sponsor = b.sponsor.trim().to_string();
    if !sponsor.starts_with("usr_") {
        return Err(Error::BadRequest("sponsor is a person's id (usr_…)".into()));
    }
    let Some(people) = a.people.get().cloned() else {
        return Err(Error::BadRequest("roll has no accounts here: a sponsor is a person who signs in".into()));
    };
    let s2 = sponsor.clone();
    let person = tokio::task::spawn_blocking(move || people.person_now(&s2)).await.map_err(|e| Error::Internal(e.to_string()))?.map_err(Error::Internal)?;
    if person.is_none() {
        return Err(Error::BadRequest(format!("{sponsor} isn't a person who can sign in")));
    }
    let s2 = sponsor.clone();
    let g = blocking(a.clone(), move |a| a.store.set_sponsor(&id, &s2)).await?;
    let name = mail_name(&g.name);
    a.tell(
        Some(&sponsor),
        None,
        format!("You sponsor the roll token \"{name}\""),
        format!("An admin named you the sponsor of \"{name}\" ({}): you answer for what it does, and confirm it still needs what it has when roll asks. Its page: {}/dashboard/access/tokens/{}\n", g.id, a.web_url(), g.id),
    );
    Ok(Json(json!(g)))
}

/// `POST /v1/access/tokens/{id}/confirm`: its sponsor (or an admin) confirms it still needs what it
/// has. The review's clock starts again, and one suspended for a missed review works again. Never a
/// token's: a review is a person's word.
pub(crate) async fn confirm(State(a): S, ext: Extensions, Path(id): Path<String>) -> Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let target = grant(&a, &id).await?;
    match who {
        Who::Operator => {}
        Who::Grant(_) => return Err(Error::Forbidden("its sponsor confirms a token themselves, never with a token".into())),
        Who::User(u) if target.sponsor.as_deref() == Some(u.user.as_str()) => {}
        Who::User(u) if answers_for(&u.user, &target) => return Err(Error::Forbidden("only its sponsor confirms it".into())),
        Who::User(_) => return Err(not_found(&id)),
    }
    Ok(Json(json!(blocking(a, move |a| a.store.confirm(&id)).await?)))
}

impl Access {
    /// Someone suspended `g`: whoever answers for it and didn't do it hears so (its owner or
    /// sponsor, on their alert feed and by mail), and the operator's feed has it.
    fn told_suspended(self: &Arc<Self>, g: &Grant, by: &str) {
        let Some(s) = &g.suspended else { return };
        let to = g.user.as_deref().or(g.sponsor.as_deref()).filter(|u| *u != by);
        self.alert_for("suspended", json!({ "grant": g.id, "name": g.name, "why": s.why, "fix": "resume" }), to);
        if let Some(user) = to {
            let name = mail_name(&g.name);
            self.tell(Some(user), None, format!("The roll token \"{name}\" was suspended"), format!("\"{name}\" ({}) was suspended: it's refused until someone resumes it, and nothing about it was lost. Its page: {}/dashboard/access/tokens/{}\n", g.id, self.web_url(), g.id));
        }
    }

    /// roll's own suspension of `g` (a missed review, a sponsor offboarded), in the audit log.
    fn audit_suspended(&self, g: &Grant, why: &str) {
        self.store.audit(&crate::store::AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(g.id.clone()),
            grant_name: Some(g.name.clone()),
            source: "access".into(),
            tool: None,
            method: "-".into(),
            route: "-".into(),
            product: Some("access".into()),
            action: Some("admin".into()),
            resource: Some(why.into()),
            decision: "suspend".into(),
            approval: None,
            status: 200,
            args: Some(json!({ "by": "roll", "why": why })),
            ip: None,
            duration_ms: 0,
            client: None,
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        });
    }

    /// An access review's pass now ([`Access::review_scan_at`]).
    pub fn review_scan(self: &Arc<Self>) -> Result<(usize, usize)> {
        self.review_scan_at(code_sql::now_ms())
    }

    /// An access review's pass as of `now`, when the policy has `reviews`: each sponsor hears of a
    /// grant of theirs newly due (`review_due` on their alert feed, and mail), and each grant past
    /// due and the grace is suspended (`suspended`, why `review_missed`, on the sponsor's feed and
    /// the operator's, audited, and the admins mailed). How many were due and suspended. Every node
    /// may run it: one write decides, so nobody hears twice.
    pub fn review_scan_at(self: &Arc<Self>, now: i64) -> Result<(usize, usize)> {
        let Some(r) = self.policy_now()?.reviews else { return Ok((0, 0)) };
        let found = self.store.review_scan(now, r.every_ms(), r.grace_ms(), r.since.unwrap_or(0))?;
        for g in &found.due {
            let due = crate::store::review_due_at(g, r.every_ms(), r.since.unwrap_or(0));
            let by = due + r.grace_ms();
            self.alert_for("review_due", json!({ "grant": g.id, "name": g.name, "due_at": due, "suspends_at": by, "fix": "confirm" }), g.sponsor.as_deref());
            let name = mail_name(&g.name);
            self.tell(
                g.sponsor.as_deref(),
                None,
                format!("Confirm the roll token \"{name}\" still needs its access"),
                format!("You sponsor \"{name}\" ({}). Confirm it still needs what it has, or revoke it: {}/dashboard/access/tokens/{}\nNot confirmed within {} days, it's suspended until someone resumes it.\n", g.id, self.web_url(), g.id, r.grace_ms() / 86_400_000),
            );
        }
        for g in &found.suspended {
            self.audit_suspended(g, SUSPENDED_REVIEW);
            self.alert_for("suspended", json!({ "grant": g.id, "name": g.name, "why": SUSPENDED_REVIEW, "sponsor": g.sponsor, "fix": "resume" }), g.sponsor.as_deref());
            let name = mail_name(&g.name);
            let text = format!("Nobody confirmed \"{name}\" ({}) in its access review, so it's suspended: refused until someone resumes it, with nothing lost. Its page: {}/dashboard/access/tokens/{}\n", g.id, self.web_url(), g.id);
            self.tell(g.sponsor.as_deref(), None, format!("The roll token \"{name}\" was suspended: its review was missed"), text.clone());
            self.tell_admins(&format!("review_missed:{}", g.id), format!("The roll token \"{name}\" was suspended: its review was missed"), text);
        }
        Ok((found.due.len(), found.suspended.len()))
    }

    /// Person `user` lost rights (roll accounts' offboarding outbox): if they can no longer sign in
    /// (disabled, deleted, SCIM-deactivated; not just no longer an admin), every grant they sponsor
    /// is suspended until an admin names a new sponsor or resumes it, each audited and alerted, and
    /// the admins mailed. How many. Blocking; an error leaves it to the outbox to try again.
    pub fn sponsor_offboarded(self: &Arc<Self>, user: &str) -> Result<usize> {
        let Some(people) = self.people.get() else { return Ok(0) };
        if people.person_now(user).map_err(Error::Internal)?.is_some() {
            return Ok(0);
        }
        let suspended = self.store.suspend_sponsored_by(user)?;
        for g in &suspended {
            self.audit_suspended(g, SUSPENDED_OFFBOARDED);
            self.alert_for("suspended", json!({ "grant": g.id, "name": g.name, "why": SUSPENDED_OFFBOARDED, "sponsor": user, "fix": "sponsor" }), None);
        }
        if !suspended.is_empty() {
            let names: Vec<String> = suspended.iter().take(20).map(|g| format!("\"{}\" ({})", mail_name(&g.name), g.id)).collect();
            self.tell_admins(
                &format!("sponsor_offboarded:{user}"),
                format!("{} roll token(s) suspended: their sponsor was offboarded", suspended.len()),
                format!("Their sponsor can no longer sign in, so these are suspended until an admin names a new sponsor (which resumes them) or resumes them: {}.\n\n{}/dashboard/access\n", names.join(", "), self.web_url()),
            );
        }
        Ok(suspended.len())
    }

    /// Person `user` lost rights (roll accounts' offboarding outbox): if they can no longer sign in,
    /// the pending approvals of their own tokens (and of tokens exchanged from them) end in one
    /// write, each card saying why ([`crate::store::ENDED_PERSON`]). How many. A request one held
    /// is refused as the gate would refuse it now whatever happens to its card (docs/permissions.md,
    /// "Suspending a grant"). Blocking; an error leaves it to the outbox to try again.
    pub fn person_offboarded(self: &Arc<Self>, user: &str) -> Result<usize> {
        let Some(people) = self.people.get() else { return Ok(0) };
        if people.person_now(user).map_err(Error::Internal)?.is_some() {
            return Ok(0);
        }
        self.store.end_approvals_of_person(user)
    }
}
