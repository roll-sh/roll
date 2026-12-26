//! The newest commit of the default branch where everything passed (docs/code/proofs.md,
//! "Green"). While main is broken it's what a deploy, a sandbox or an agent starts from, so one
//! bad landing stops nobody else.
//!
//! It moves forward only: a run of an older head that ends late doesn't take it back. A default
//! branch that was rewritten (the old green isn't on it) starts over.

use crate::broken::BROKEN_MAIN;
use crate::model::{RepoRow, WorkState};
use crate::{Code, Result, cs_id, webhooks};
use code_sql::params;
use code_store::ChangesetId;
use serde_json::{Value, json};
use tracing::warn;

impl Code {
    /// Everything passed at `cs`, a head of the default branch: `green` follows it, with an event
    /// when it moved.
    pub fn set_green(&self, r: &RepoRow, cs: &ChangesetId) -> Result<()> {
        let was = self.green_of(r)?;
        if let Some(was) = &was
            && self.store.is_fp_ancestor(&r.id, cs, was)?
            && self.head(r)?.is_some_and(|h| self.store.is_fp_ancestor(&r.id, was, &h).unwrap_or(false))
        {
            return Ok(());
        }
        let git = self.store.git_of(&r.id, cs)?.map(|(c, _)| c.hex());
        let (id, was) = (cs_id(cs), was.map(|w| cs_id(&w)));
        let data = json!({ "branch": r.default_branch, "changeset": id, "git": git, "was": was });
        let mut promised = self.db.write(|c| {
            let mut p = webhooks::Promises::default();
            c.execute(
                "INSERT INTO repo_queue (repo_id, last_green, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (repo_id) DO UPDATE SET last_green = excluded.last_green, updated_at = excluded.updated_at",
                params![r.id, id, crate::db::now()],
            )?;
            p.promise(c, &r.id, "green", &id, Some(&data))?;
            Ok(p)
        })?;
        self.emit_kept(&mut promised, &r.id, "green", data);
        Ok(())
    }

    fn green_of(&self, r: &RepoRow) -> Result<Option<ChangesetId>> {
        Ok(match self.db.repo_queue(&r.id)?.last_green {
            Some(g) => self.store.resolve(&r.id, &g)?,
            None => None,
        })
    }

    /// Where new work on the default branch starts: its head, or while an open `broken-main` item
    /// says it's broken, its last green commit. A repo that was never green starts at its head.
    pub fn start_at(&self, r: &RepoRow) -> Result<Option<ChangesetId>> {
        let Some(head) = self.head(r)? else { return Ok(None) };
        if !self.main_is_broken(r)? {
            return Ok(Some(head));
        }
        Ok(Some(match self.green_of(r)? {
            Some(g) if self.store.is_fp_ancestor(&r.id, &g, &head)? => g,
            _ => head,
        }))
    }

    /// While the default branch is broken: the git commit new work starts from instead of its head.
    pub(crate) fn start_while_broken(&self, r: &RepoRow) -> Result<Option<String>> {
        let start = self.start_at(r)?;
        match start {
            Some(s) if Some(s) != self.head(r)? => Ok(Some(self.store.derive_git(&r.id, &s)?.0.hex())),
            _ => Ok(None),
        }
    }

    fn main_is_broken(&self, r: &RepoRow) -> Result<bool> {
        Ok(self.db.work_items(&r.id, None, Some(BROKEN_MAIN), 200)?.iter().any(|w| !matches!(w.state, WorkState::Done | WorkState::Closed)))
    }

    /// `GET /v1/code/repos/{owner}/{repo}/green`.
    pub fn green_view(&self, r: &RepoRow) -> Result<Value> {
        let named = |cs: &ChangesetId| -> Result<Value> {
            let info = self.store.info(&r.id, cs)?;
            Ok(json!({
                "changeset": cs_id(cs),
                "git": self.store.git_of(&r.id, cs)?.map(|(c, _)| c.hex()),
                "summary": info.map(|i| i.summary),
            }))
        };
        let head = self.head(r)?;
        let green = match (&head, self.green_of(r)?) {
            (Some(h), Some(g)) if self.store.is_fp_ancestor(&r.id, &g, h)? => Some(g),
            _ => None,
        };
        let depth = |cs: &ChangesetId| -> Result<u64> { Ok(self.store.meta(&r.id, cs)?.map_or(0, |m| m.depth)) };
        let behind = match (&head, &green) {
            (Some(h), Some(g)) => Some(depth(h)?.saturating_sub(depth(g)?)),
            _ => None,
        };
        let items: Vec<Value> = self
            .db
            .work_items(&r.id, None, Some(BROKEN_MAIN), 200)?
            .iter()
            .filter(|w| !matches!(w.state, WorkState::Done | WorkState::Closed))
            .map(|w| json!({ "number": w.number, "title": w.title, "since": w.created_at }))
            .collect();
        let start = self.start_at(r)?;
        Ok(json!({
            "repo": r.full_name(),
            "branch": r.default_branch,
            "green": green.as_ref().map(named).transpose()?,
            "head": head.as_ref().map(named).transpose()?,
            // Landings since green. They may be fine: nobody has said so yet.
            "behind": behind,
            "broken": items,
            "start": start.as_ref().map(named).transpose()?,
        }))
    }

    /// `refs/green/<default branch>` as git sees it: read-only (a push outside `refs/heads/` and
    /// `refs/tags/` is refused) and made for the answer, so no mirror carries it.
    pub(crate) fn green_ref(&self, r: &RepoRow) -> Option<(String, code_store::Oid)> {
        let found = || -> Result<Option<code_store::Oid>> {
            let (Some(g), Some(head)) = (self.green_of(r)?, self.head(r)?) else { return Ok(None) };
            if !self.store.is_fp_ancestor(&r.id, &g, &head)? {
                return Ok(None);
            }
            Ok(Some(match self.store.git_of(&r.id, &g)? {
                Some((c, _)) => c,
                None => self.store.derive_git(&r.id, &g)?.0,
            }))
        };
        match found() {
            Ok(oid) => oid.map(|o| (format!("refs/green/{}", r.default_branch), o)),
            Err(e) => {
                warn!(repo = %r.full_name(), error = %e, "reading green for a ref listing");
                None
            }
        }
    }
}
