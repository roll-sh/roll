//! Another change's service in a preview (docs/previews.md, "Another change's service in this
//! preview"): `@roll preview with acme/api#481` runs another repo of the project at that change's
//! head here, in place of its usual head (its branch of this change's name, else its default
//! branch), and follows it as it's pushed, until that change lands or closes.
//!
//! Three things are checked before anything is kept, in this order, and nothing of the other
//! repo is read before the first two hold:
//!
//! - the other repo is one the project stands for (`Workspace::trusts`: a canvas proves nothing
//!   about who owns what's on it);
//! - whoever asked can push to it too, as roll code vouches for them (`Commenter::can_push`);
//! - the change's code is the repo's own: never a fork's head, approved or not (an approval is
//!   for running it in its own repo's preview, with that project's say; here it would run with
//!   this project's data on someone else's word).
//!
//! The first and the last are read again every time the head is followed (each discovery), and
//! a pairing that no longer holds is let go of there.

use super::*;
use crate::With;
use code_control::ext::Commenter;

impl Engine {
    /// The repo on `project`'s canvas that `named` (`owner/name`, as someone wrote it) is, when
    /// the project stands for it and it isn't `own` (the preview's change's repo): the canvas's
    /// name for it, which is what the preview's services are kept under.
    fn other_repo(&self, project: &roll_workspace::Project, named: &str, own: &str) -> Option<String> {
        project
            .resources
            .iter()
            .filter(|x| x.kind == roll_workspace::Kind::Repo && self.workspace.trusts(project, x.kind, &x.r#ref))
            .map(|x| x.r#ref.as_str())
            .find(|canvas| (canvas.eq_ignore_ascii_case(named) || self.source.same_repo(canvas, named)) && !(*canvas == own || self.source.same_repo(canvas, own)))
            .map(str::to_string)
    }

    /// The changes the preview's other repos run at (`@roll preview with …`).
    pub(super) fn with(&self, id: &str) -> Result<Vec<With>> {
        Ok(self.store.runtime_fact::<Vec<With>>(id, crate::WITH)?.unwrap_or_default())
    }

    fn set_with(&self, id: &str, with: &[With]) -> Result<bool> {
        self.store.set_runtime_fact(id, crate::WITH, (!with.is_empty()).then_some(&with))
    }

    /// `by` asks that `repo` (another repo of the preview's project, `owner/name` as written)
    /// run at the head of its change `#number` in preview `id`, in place of its usual head.
    /// `asker` is them, as roll code vouches for them on that repo; that they can push to the
    /// preview's own repo is the caller's check. Refused, saying why, unless the project stands
    /// for the repo, they can push to it too, and the change is an open one whose code is the
    /// repo's own. One change per repo: asking again for the same repo replaces it.
    pub async fn pair(&self, id: &str, repo: &str, number: u64, by: &str, asker: &dyn Commenter) -> Result<Preview> {
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        let project = self.workspace.get(roll_workspace::Scope::All, &r.project_id)?;
        let Some(canvas) = self.other_repo(&project, repo, &r.repo) else {
            return Err(Error::BadRequest(format!("`{repo}` isn't another repo this preview's project stands for: only a repo of the same project runs here")));
        };
        if !asker.can_push(&canvas).await {
            return Err(Error::Forbidden(format!("you'd need to be able to push to `{repo}` too, as far as roll can tell from here (a comment on its own host, or a thread in roll)")));
        }
        let gone = || Error::NotFound(format!("`{repo}` has no open change #{number}"));
        let number_i = i64::try_from(number).map_err(|_| gone())?;
        let c = self.source.change_called(&canvas, number_i).await.map_err(|e| Error::Internal(format!("{e:#}")))?.filter(|c| c.open).ok_or_else(gone)?;
        // Never a fork's head, approved or not: its approval isn't this project's.
        if !c.trusted {
            return Err(Error::Forbidden(format!("`{repo}#{number}` is code from outside `{repo}` (a fork's), which never runs in another change's preview, approved or not")));
        }
        let url = self.source.change_url(&c.id).await;
        let mut with = self.with(id)?;
        with.retain(|w| w.repo != canvas);
        with.push(With { repo: canvas.clone(), change: c.id.clone(), number: c.number, merge_request: c.github_pr, head: c.head.clone(), url, by: by.to_string(), at: self.store.now_ms()? });
        with.sort_by(|a, b| a.repo.cmp(&b.repo));
        if self.set_with(id, &with)? {
            self.store.log(id, &format!("{by} asked for {canvas} at the head of {canvas}#{number} here ({}): its services follow that change until it lands or closes", short(&c.head)))?;
            self.converge_now(&r)?;
        }
        self.store.preview(id)
    }

    /// `by` asks that `repo` run at its usual head in preview `id` again.
    pub async fn unpair(&self, id: &str, repo: &str, by: &str) -> Result<Preview> {
        let r = self.store.row(id)?;
        let mut with = self.with(id)?;
        let Some(at) = with.iter().position(|w| w.repo.eq_ignore_ascii_case(repo) || self.source.same_repo(&w.repo, repo)) else {
            return Err(Error::BadRequest(format!("this preview doesn't run `{repo}` at another change's head")));
        };
        let was = with.remove(at);
        self.set_with(id, &with)?;
        self.store.log(id, &format!("{by} asked for {} at its usual head again (it ran {}'s)", was.repo, was.label()))?;
        self.converge_now(&r)?;
        self.store.preview(id)
    }

    /// Converge `r` on the next pass (its other repos' heads are read again there), and tell its
    /// change when it's done.
    fn converge_now(&self, r: &Row) -> Result<()> {
        self.store.update(&r.id, |row| row.next_at = 0)?;
        self.want(&r.project_id);
        self.kick();
        Ok(())
    }

    /// The head `repo` (another repo of the project than `r`'s own) runs at in `r`: the head of
    /// the change it was paired with, as it was last followed ([`Engine::follow_with`], the one
    /// place that reads that change again and lets go of one that may no longer run here), else
    /// its usual one ([`Engine::head_for`]: its branch of the preview's name, else its default
    /// branch's, `default` when the caller read it).
    pub(super) async fn other_head(&self, r: &Row, repo: &str, default: Option<Option<String>>) -> anyhow::Result<Option<String>> {
        if let Some(w) = self.with(&r.id)?.into_iter().find(|w| w.repo == repo) {
            return Ok(Some(w.head));
        }
        self.head_for(repo, r.branch.as_deref(), default).await
    }

    /// Follow the changes `r` was paired with, each discovery: a head that moved is kept (and
    /// said), and a pairing whose change landed, closed or went, whose code isn't its repo's own
    /// any more, or whose repo the project no longer stands for (`repos`: the ones it does) ends,
    /// its repo back at its usual head, said in the activity. `true` when anything changed: the
    /// preview converges, and its change is told.
    pub(super) async fn follow_with(&self, r: &Row, repos: &[String]) -> anyhow::Result<bool> {
        let was = self.with(&r.id)?;
        if was.is_empty() {
            return Ok(false);
        }
        let mut now = Vec::new();
        for mut w in was.iter().cloned() {
            let ended = if !repos.contains(&w.repo) {
                Some("its repo is no longer one this project stands for")
            } else {
                match self.source.change(&w.change).await? {
                    None => Some("that change was deleted"),
                    Some(c) if !c.open => Some("that change landed or closed"),
                    Some(c) if !c.trusted => Some("that change's code isn't its repo's own any more"),
                    Some(c) => {
                        if c.head != w.head {
                            self.store.log(&r.id, &format!("{} was pushed: {} runs at {} here", w.label(), w.repo, short(&c.head)))?;
                            w.head = c.head;
                        }
                        None
                    }
                }
            };
            match ended {
                Some(why) => self.store.log(&r.id, &format!("{} runs at its usual head again: it ran {}'s, and {why}", w.repo, w.label()))?,
                None => now.push(w),
            }
        }
        if now == was {
            return Ok(false);
        }
        self.set_with(&r.id, &now)?;
        self.store.update(&r.id, |row| row.next_at = 0)?;
        Ok(true)
    }
}
