//! A sign-off from the people a project names (docs/previews.md, "A sign-off from the people you
//! name"; Chromatic's UI Review, of the preview as a whole). The project's `sign_off_people`, and
//! whoever a change adds with `@roll preview sign-off @handle`, are asked once its preview is up
//! at a head: each is read then (one of the project's members whose own role opens its previews;
//! never the change's own author), mailed once, and signs off from roll. `roll/sign-off` passes
//! once every one asked has, at that head; a new head asks again.
//!
//! A sign-off is a person's, signed in to roll: the preview's own page only links to roll (its
//! script could click for anyone), and no token, bot or operator gives one.

use super::Engine;
use crate::ports::{ChangeInfo, Names};
use crate::settings::{Settings, SignOffRule, sign_off_handle};
use crate::store::{Named, Row};
use crate::{Desired, Error, Preview, Result, SignOffState, State};
use tracing::warn;

/// Whether the person who goes by `names` is change `c`'s author: its own word for them against
/// every name of theirs, or its pull request's opener as GitHub checked it against their linked
/// GitHub logins ([`Engine::authored_by`]'s reading).
fn authored(c: &ChangeInfo, names: &Names) -> bool {
    let is = |theirs: &[String], author: &str| {
        let author = author.trim_start_matches('@');
        !author.is_empty() && theirs.iter().any(|n| n.eq_ignore_ascii_case(author))
    };
    is(&names.all(), &c.author) || c.github_login().is_some_and(|login| is(&names.github, login))
}

impl Engine {
    /// Everyone named for `r`'s sign-off: its project's people, then its change's own.
    fn sign_off_names(&self, r: &Row, s: &Settings) -> Result<Vec<String>> {
        let mut named = s.sign_off_people.clone();
        for h in self.store.sign_off_named(&r.id)? {
            if !named.contains(&h) {
                named.push(h);
            }
        }
        Ok(named)
    }

    /// The account of each of `handles` that names one of `project`'s members whose own role opens
    /// its previews now (`None`: nobody like that, whether or not the handle is someone's), with
    /// every name they go by. Read for sure: an error refuses.
    async fn sign_off_members(&self, project: &str, handles: Vec<String>) -> Result<Vec<(String, Option<(String, Names)>)>> {
        let Some(visitors) = self.visitors.get().cloned() else {
            return Err(Error::Internal("reading the project's members: roll's accounts aren't on this node".into()));
        };
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            handles
                .into_iter()
                .map(|h| {
                    let member = match visitors.account(&h)?.filter(|user| visitors.opens(user, &project)) {
                        Some(user) => {
                            let names = visitors.names_of(&user)?;
                            Some((user, names))
                        }
                        None => None,
                    };
                    Ok((h, member))
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))?
        .map_err(|e| Error::Internal(format!("reading the project's members: {e:#}")))
    }

    /// `handles` newly named in project `project`'s `sign_off_people`: each must be one of its
    /// members whose own role opens its previews, as a note's assignee is. Anyone else is a 400
    /// that says the same whether the handle names nobody or someone who isn't the project's.
    pub async fn check_sign_off_people(&self, project: &str, handles: Vec<String>) -> Result<()> {
        if handles.is_empty() {
            return Ok(());
        }
        match self.sign_off_members(project, handles).await?.into_iter().find(|(_, member)| member.is_none()) {
            Some((h, _)) => Err(Error::BadRequest(format!("sign_off_people: {h} isn't one of this project's members who can open its previews: a sign-off is asked of one of them"))),
            None => Ok(()),
        }
    }

    /// Change preview `r`, up at its head, asks the people named to sign off there (each report
    /// of it; nothing once everyone named was read at this head). Best effort: while it can't
    /// (its change, the project's members or roll's accounts unreadable) nobody was asked, and
    /// the sign-off reads `pending`, which holds a `required` one.
    pub(super) async fn ask_sign_off(&self, r: &Row, s: &Settings) {
        if let Err(e) = self.ask_sign_off_at(r, s).await {
            warn!(preview = %r.id, error = %e, "previews: asking for its sign-off");
        }
    }

    async fn ask_sign_off_at(&self, r: &Row, s: &Settings) -> Result<()> {
        let Some(change) = r.change_id.as_deref() else { return Ok(()) };
        if s.sign_off == SignOffRule::Off || r.desired == Desired::Deleted || !matches!(r.state, State::Ready | State::Sleeping) {
            return Ok(());
        }
        let named = self.sign_off_names(r, s)?;
        if self.store.sign_off_asked(&r.id, &r.head, &named)? {
            return Ok(());
        }
        let Some(c) = self.source.change(change).await.map_err(|e| Error::Internal(format!("reading the change's author: {e}")))? else { return Ok(()) };
        let people: Vec<(String, Named)> = self
            .sign_off_members(&r.project_id, named)
            .await?
            .into_iter()
            .map(|(h, member)| match member {
                // Its own author is never asked: someone else looks at it.
                Some((_, names)) if authored(&c, &names) => (h, Named::Author),
                Some((user, _)) => (h, Named::Asked(user)),
                None => (h, Named::Gone),
            })
            .collect();
        let line = |l: &str| l.chars().filter(|c| !c.is_control()).take(200).collect::<String>();
        let of = match r.number {
            Some(n) => format!("{} #{n}", r.repo),
            None => r.repo.clone(),
        };
        let web = self.cfg.web_url.as_deref().unwrap_or("").trim_end_matches('/');
        let sheet = format!("{web}/dashboard/projects/{}/previews?preview={}&fb_sign_off=1", crate::visit::encode(&r.project_id), r.id);
        let open = self.store.services(&r.id).ok().and_then(|s| s.into_iter().find(|s| !s.worker)).map(|s| format!("Open it: {}\n", s.url)).unwrap_or_default();
        let text = format!(
            "The preview of {of}, \"{}\", is up at {} and waits for your sign-off: look at it as a whole, then sign off in roll.\n\n{open}Sign off in roll: {sheet}\nYou're asked because you're named to sign off on its previews. A new push asks again.",
            line(&r.title),
            super::short(&r.head),
        );
        let asked = self.store.ask_sign_offs(&r.id, &r.head, &people, Some((&format!("Sign off on the preview of {of}"), &text)))?;
        if !asked.is_empty() {
            let who: Vec<&str> = people.iter().filter(|(_, n)| matches!(n, Named::Asked(a) if asked.contains(a))).map(|(h, _)| h.as_str()).collect();
            self.store.log(&r.id, &format!("asked {} to sign off at {}", who.join(", "), super::short(&r.head)))?;
        }
        Ok(())
    }

    /// `POST …/{id}/sign-off`: the person `user` (`usr_…`, signed in to roll as `by`; `None`: a
    /// token, a bot or the operator, which never sign off) accepts the change's preview as a
    /// whole at its head (`seen`: the head they looked at; a newer one is a 409). Only someone
    /// asked there: named for it, one of the project's members whose own role opens its previews
    /// now, and never the change's own author (read for sure: an error refuses). The change and
    /// its pull request say so at once.
    pub async fn sign_off(&self, id: &str, user: Option<&str>, by: &str, seen: Option<&str>) -> Result<Preview> {
        let r = self.store.row(id)?;
        let Some(change) = r.change_id.as_deref() else {
            return Err(Error::BadRequest("only a change's preview is signed off".into()));
        };
        let s = self.store.settings(&r.project_id)?;
        if s.sign_off == SignOffRule::Off {
            return Err(Error::Conflict("this project's previews ask for no sign-off (`sign_off` is off in its preview rules)".into()));
        }
        let Some(user) = user else {
            return Err(Error::Forbidden("a sign-off is a person's, signed in to roll: not a token's, a bot's or the operator's".into()));
        };
        let not_asked = || Error::Forbidden("a sign-off is given by the people named for it, and you aren't asked for this one".into());
        let names = {
            let Some(visitors) = self.visitors.get().cloned() else { return Err(not_asked()) };
            let (user, project) = (user.to_string(), r.project_id.clone());
            tokio::task::spawn_blocking(move || if visitors.opens(&user, &project) { visitors.names_of(&user).map(Some) } else { Ok(None) })
                .await
                .map_err(|e| Error::Internal(e.to_string()))?
                .map_err(|e| Error::Internal(format!("reading who you are: {e:#}")))?
                .ok_or_else(not_asked)?
        };
        let c = self.source.change(change).await.map_err(|e| Error::Internal(format!("reading the change's author: {e}")))?.ok_or_else(|| Error::NotFound(format!("no change {change}")))?;
        if c.author.is_empty() || c.author == "github" {
            return Err(Error::Conflict("the change's author isn't known, so nobody can be told apart from them".into()));
        }
        if authored(&c, &names) {
            return Err(Error::Forbidden("the change's own author can't sign off on its preview: someone else looks at it".into()));
        }
        // Someone named a moment ago is asked before they sign (no report may have run since).
        self.ask_sign_off_at(&r, &s).await?;
        let (head, new) = self.store.sign_off(id, user, seen)?;
        if new {
            self.store.log(id, &format!("{by} signed off at {}", super::short(&head)))?;
            self.report(r).await;
        }
        self.store.view(self.store.row(id)?)
    }

    /// `@roll preview sign-off …` from `by`, someone who can push to the change (the caller
    /// checked): `@a @b` adds them to the people its project names (each one of the project's
    /// members whose own role opens its previews; never takes one of the project's away), `none`
    /// takes the change's own additions back, and nothing more says who is asked and who signed
    /// off. What was done, said for the answer.
    pub async fn name_sign_off(&self, id: &str, words: &[String], by: &str) -> Result<String> {
        let r = self.store.row(id)?;
        let s = self.store.settings(&r.project_id)?;
        if s.sign_off == SignOffRule::Off || r.change_id.is_none() {
            return Err(Error::BadRequest("this project's previews ask for no sign-off: `sign_off` is off in its preview rules".into()));
        }
        match words {
            [] => {}
            [none] if none.eq_ignore_ascii_case("none") => {
                if self.store.clear_sign_off_named(id)? > 0 {
                    self.store.log(id, &format!("{by} took back the people this change added to its sign-off"))?;
                }
            }
            words => {
                let mut handles = Vec::new();
                for w in words {
                    let h = sign_off_handle(w).ok_or_else(|| Error::BadRequest(format!("{w:?} isn't a roll handle: `@roll preview sign-off @handle …`, or `none` to take this change's own back")))?;
                    if !handles.contains(&h) {
                        handles.push(h);
                    }
                }
                if let Some((h, _)) = self.sign_off_members(&r.project_id, handles.clone()).await?.into_iter().find(|(_, member)| member.is_none()) {
                    return Err(Error::BadRequest(format!("{h} isn't one of this project's members who can open its previews: a sign-off is asked of one of them")));
                }
                let new = self.store.name_sign_off(id, &handles, &s.sign_off_people, by)?;
                if !new.is_empty() {
                    self.store.log(id, &format!("{by} added {} to this change's sign-off", new.join(", ")))?;
                }
            }
        }
        if !words.is_empty() {
            let r = self.store.row(id)?;
            self.report(r).await;
        }
        let p = self.store.view(self.store.row(id)?)?;
        let Some(sign) = p.sign_off else { return Ok("This change's preview asks for no sign-off.".into()) };
        let said: Vec<String> = sign
            .people
            .iter()
            .map(|x| match (x.at, x.not_asked) {
                (Some(_), _) => format!("{} signed off", x.name),
                (None, Some("author")) => format!("{} isn't asked (its author)", x.name),
                (None, Some(_)) => format!("{} isn't asked (not one of the project's members who can open its previews)", x.name),
                (None, None) if sign.state == SignOffState::Pending => format!("{} is asked once its preview is up", x.name),
                (None, None) => format!("{} is asked", x.name),
            })
            .collect();
        Ok(format!("Sign-off on this change's preview at `{}`: {}.", super::short(&sign.head), said.join(", ")))
    }
}
