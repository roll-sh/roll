//! What a bot may not do (docs/code/bots.md §4.2, §4.3), each enforced in one place: the branches
//! it pushes ([`BotCaller::may_push`], read by the git adapter and by a machine's git grant), the
//! refusals of approving, landing and resolving others' threads, and the `bot_authored` blocker
//! in [`Code::blockers`] that holds a bot's change until a person with write access approves.

use super::BotCaller;
use crate::change_reads::Reads;
use crate::db::now;
use crate::model::{Blocker, Change, ChangeState, RepoRow};
use crate::review::{ReviewerKind, Verdict};
use crate::{Caller, Code, Error, RepoPermission, Result};
use code_sql::{OptionalExtension, params};
use code_store::ChangesetId;
use std::collections::HashMap;

/// How far back from a change's head the blocker looks for a bot's changesets.
const WALK: usize = 500;

impl BotCaller {
    /// A manager works directly for a person in chat. Leading a goal, routine work
    /// and standing agent credentials retain the planning-only grant.
    pub(crate) fn planning_only(&self) -> bool {
        self.bot.can_lead && self.chat.is_none()
    }

    /// Whether this bot may push `refname` in `r` (§4.2): a branch of its own
    /// (`refs/heads/bot/<handle>/…`), or the branch of the change its turn was asked on, when that
    /// change is in `r` and its branch isn't the default branch. Never a tag, a delete's
    /// `refs/land/…` or anything else.
    pub fn may_push(&self, code: &Code, r: &RepoRow, refname: &str) -> bool {
        if self.planning_only() {
            return false;
        }
        let Some(branch) = refname.strip_prefix("refs/heads/") else { return false };
        if branch == r.default_branch {
            return false;
        }
        // Its own: `bot/<handle>/…`, or where it's masked (a person's bot in an org) `bot/<id>/…`.
        if branch.strip_prefix(&format!("bot/{}/", super::assistant::branch_who(&self.bot, &r.owner_id))).is_some_and(|rest| !rest.is_empty()) {
            return true;
        }
        let Some(turn) = &self.turn else { return false };
        let subject: Option<(String, String)> = code
            .db
            .sql()
            .query_row("SELECT s.subject_kind, s.subject_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?", [turn.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .ok()
            .flatten();
        match subject {
            Some((kind, id)) if kind == "change" => {
                code.db.change(&id).ok().flatten().is_some_and(|c| c.repo_id == r.id && c.branch.as_deref() == Some(branch) && !matches!(c.state, ChangeState::Landed | ChangeState::Closed))
            }
            _ => false,
        }
    }
}

/// What a bot reads when git refuses one of its refs.
pub(crate) fn bot_ref_refusal(handle: &str) -> String {
    format!("bot_ref: Bots push only to bot/{handle}/… or the change they were asked on.")
}

impl Code {
    /// `403 bot_land`: a bot never lands, enqueues or bypasses (§4.2).
    pub(crate) fn refuse_bot_land(caller: &Caller) -> Result<()> {
        match caller.bot() {
            Some(_) => Err(Error::Coded(403, "bot_land", "Bots don't land. A person lands this change.".into())),
            None => Ok(()),
        }
    }

    /// `403 person_reopen`: reopening is a person's call (a closed pull request may be one a person
    /// turned down): no bot, no agent's token. An agent makes a new change instead.
    pub(crate) fn refuse_agent_reopen(caller: &Caller) -> Result<()> {
        if caller.bot().is_some() || caller.agent().is_some() {
            return Err(Error::Coded(403, "person_reopen", "A person reopens a pull request: an agent makes a new one.".into()));
        }
        Ok(())
    }

    /// `403 person_revert`: undoing a landed pull request is a person's call: no bot, no agent's
    /// token. An agent makes a change of its own that undoes it.
    pub(crate) fn refuse_agent_revert(caller: &Caller) -> Result<()> {
        if caller.bot().is_some() || caller.agent().is_some() {
            return Err(Error::Coded(403, "person_revert", "A person reverts a pull request: an agent makes a change that undoes it.".into()));
        }
        Ok(())
    }

    /// `403 person_auto_land`: auto-land lands as a person's own landing.
    pub(crate) fn refuse_agent_auto_land(caller: &Caller) -> Result<()> {
        if caller.bot().is_some() || caller.agent().is_some() {
            return Err(Error::Coded(403, "person_auto_land", "A person turns on auto-land: an agent lands when it's ready, or asks.".into()));
        }
        Ok(())
    }

    /// `403 person_update`: Update branch is a person's (an agent merges on its own machine and
    /// pushes, as it does any change).
    pub(crate) fn refuse_agent_update(caller: &Caller) -> Result<()> {
        if caller.bot().is_some() || caller.agent().is_some() {
            return Err(Error::Coded(403, "person_update", "A person updates a pull request's branch here: an agent merges and pushes.".into()));
        }
        Ok(())
    }

    /// `403 lead_no_code`: a planning turn writes no code (§7.5): no change, no clone, no publish, no
    /// git grant. Enforced here and in [`BotCaller::may_push`], not by its prompt.
    pub(crate) fn refuse_lead_code(caller: &Caller) -> Result<()> {
        match caller.bot() {
            Some(b) if b.planning_only() => Err(Error::Coded(403, "lead_no_code", format!("Ask @{} directly in your signed-in chat to write code. It only plans and delegates here.", b.bot.handle))),
            _ => Ok(()),
        }
    }

    /// `403 bot_approve`: a bot never approves a change, nor a run of code from outside (§4.2).
    pub(crate) fn refuse_bot_approve(caller: &Caller) -> Result<()> {
        match caller.bot() {
            Some(_) => Err(Error::Coded(403, "bot_approve", "Bots don't approve. Leave a comment or request changes.".into())),
            None => Ok(()),
        }
    }

    /// `403 needs_session`: what a person decides for a bot or a goal (approving a goal's plan,
    /// answering a bot's request, undoing a bot's action, their own plan for bots) is decided in
    /// their signed-in session, or by the operator's own token: never with a token of any kind,
    /// an agent's, an automation's, a review app's, an owner's or the person's own scoped one
    /// (§4.2). Checked after the route found what it acts on, so who can't see it still gets its
    /// 404. `what` and the dashboard `page` (a path) are for the refusal. rolld's gate refuses the
    /// same rows first (roll-access's `session_only`).
    pub(crate) fn person_decides(&self, caller: &Caller, via: crate::api::Via, what: &str, page: &str) -> Result<()> {
        match caller {
            Caller::Anonymous => Err(Error::Unauthorized),
            _ if Self::in_person(caller, via) => Ok(()),
            _ => Err(Error::Coded(403, "needs_session", format!("{what} needs your signed-in session: {}{page}", self.config.web_url.trim_end_matches('/')))),
        }
    }

    /// Whether a person is here themselves: their signed-in session, or the operator's own token.
    /// Never a token of any kind (a scoped or OAuth grant, an owner's, an agent's), which anything
    /// holding it, or an agent that read outsiders' words, can use, and never a call through roll's
    /// MCP server, on a session or the operator's token too ([`crate::api::Via::McpServer`]).
    pub(crate) fn in_person(caller: &Caller, via: crate::api::Via) -> bool {
        use crate::api::Via;
        matches!((caller, via), (Caller::Owner { bot: None, .. } | Caller::Admin, Via::Session) | (Caller::Admin, Via::Bearer))
    }

    /// `403 bot_resolve`: a bot resolves only the threads it started (§4.2). `started_by_it`:
    /// the thread's first comment is this caller's.
    pub(crate) fn refuse_bot_resolve(caller: &Caller, started_by_it: bool) -> Result<()> {
        match caller.bot() {
            Some(_) if !started_by_it => Err(Error::Coded(403, "bot_resolve", "Bots resolve only their own threads.".into())),
            _ => Ok(()),
        }
    }

    /// Note that a bot pushed or wrote `changeset` in `repo_id` (the blocker reads it).
    /// Before it's anywhere it can land from: without the note it isn't written.
    pub(crate) fn note_bot_write(&self, repo_id: &str, changeset: &str, bot_id: &str) -> Result<()> {
        self.db.sql().write(|c| {
            c.execute("INSERT INTO bot_written (repo_id, changeset, bot_id, at) VALUES (?, ?, ?, ?) ON CONFLICT (repo_id, changeset) DO NOTHING", params![repo_id, changeset, bot_id, now()])
        })?;
        Ok(())
    }

    /// Say it in the audit log of the org it was in.
    pub(crate) fn audit_bot_write(&self, repo_id: &str, changeset: &str, bot_id: &str) {
        // A person's own bot writing in an org's repo is in the org's audit log (§4.7).
        let repo = self.db.repo_by_id(repo_id).ok().flatten().map(|r| r.full_name());
        super::assistant::audit_repo(self, bot_id, repo_id, None, "pushed", serde_json::json!({ "repo": repo, "changeset": changeset }));
    }

    /// The bot that wrote a changeset between `c`'s base and head, first-parent from its head.
    pub(crate) fn bot_in(&self, r: &RepoRow, c: &Change) -> Result<Option<String>> {
        // Most repos hold no changeset a bot wrote: then there's nothing to walk. Every GitHub
        // sync checks each open change's blockers, and the walk reads a changeset a step.
        let any = self.db.sql().query_row("SELECT 1 FROM bot_written WHERE repo_id = ? LIMIT 1", params![r.id], |_| Ok(())).optional()?;
        if any.is_none() {
            return Ok(None);
        }
        let Some(mut at) = self.store.resolve(&r.id, &c.head)? else { return Ok(None) };
        let base = self.store.resolve(&r.id, &c.base)?;
        for _ in 0..WALK {
            if Some(at) == base {
                return Ok(None);
            }
            let id = crate::cs_id(&at);
            let bot: Option<String> =
                self.db.sql().query_row("SELECT bot_id FROM bot_written WHERE repo_id = ? AND changeset = ?", params![r.id, id], |row| row.get(0)).optional()?;
            if bot.is_some() {
                return Ok(bot);
            }
            let Some(parent) = self.store.meta(&r.id, &at)?.and_then(|m| m.cs.parents.first().copied()) else { return Ok(None) };
            at = parent;
        }
        Ok(None)
    }

    /// [`bot_in`](Self::bot_in) of several changes, by change, with their heads and bases resolved.
    pub(crate) fn bots_in(&self, r: &RepoRow, changes: &[&Change], revisions: &HashMap<String, Option<ChangesetId>>) -> Result<HashMap<String, String>> {
        let any = self.db.sql().query_row("SELECT 1 FROM bot_written WHERE repo_id = ? LIMIT 1", params![r.id], |_| Ok(())).optional()?;
        if changes.is_empty() || any.is_none() {
            return Ok(HashMap::new());
        }
        let at = |rev: &str| revisions.get(rev).copied().flatten();
        let mut walks = Vec::new();
        for c in changes {
            let (mut next, base) = (at(&c.head), at(&c.base));
            let mut walk = Vec::new();
            while let Some(id) = next.filter(|id| Some(*id) != base && walk.len() < WALK) {
                walk.push(crate::cs_id(&id));
                next = self.store.meta(&r.id, &id)?.and_then(|m| m.cs.parents.first().copied());
            }
            walks.push((&c.id, walk));
        }
        let all: Vec<String> = walks.iter().flat_map(|(_, w)| w).cloned().collect();
        let mut wrote: HashMap<String, String> = HashMap::new();
        for (list, mut args) in crate::change_reads::in_lists(&all) {
            args.push(r.id.clone());
            wrote.extend(self.db.sql().query(&format!("SELECT changeset, bot_id FROM bot_written WHERE changeset IN ({list}) AND repo_id = ?"), args, |row| Ok((row.get(0)?, row.get(1)?)))?);
        }
        Ok(walks.into_iter().filter_map(|(id, walk)| Some((id.clone(), walk.iter().find_map(|cs| wrote.get(cs))?.clone()))).collect())
    }

    /// `owner_bot_settings.second_person` (§4.3) of the repo's owner, read now: the approver
    /// can't be the one who asked.
    fn second_person(&self, owner_id: &str) -> Result<bool> {
        Ok(super::credential::owner_settings(self.db.sql(), owner_id)?.second_person)
    }

    /// `bot_authored` (§4.3): a bot wrote a changeset of `c` since its base, and no person with
    /// write access to `r` now has approved it at its current revision.
    pub(crate) fn bot_blocker(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Result<Option<Blocker>> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Ok(None);
        }
        let Some(bot_id) = reads.bot_in(self, r, c)? else { return Ok(None) };
        // A person's own bot in an org's repo is "@ana's bot" there (§4.7).
        let handle = super::bot_by_id(self.db.sql(), &bot_id).ok().flatten().map_or_else(
            || "a bot".to_string(),
            |b| if super::assistant::masked_in(&b, &r.owner_id) { super::assistant::label(self, &b) } else { format!("@{}", b.handle) },
        );
        // Who asked for it: the newest turn of the bot's session on this change, for second_person.
        let asker: Option<String> = self
            .db
            .sql()
            .query_row(
                "SELECT t.asked_by FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE s.bot_id = ? AND s.subject_kind = 'change' AND s.subject_id = ? ORDER BY t.created_at DESC LIMIT 1",
                params![bot_id, c.id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let second = self.second_person(&r.owner_id)?;
        let asker_name = asker.as_deref().map(|a| self.owner_name_of(a));
        let mut approved = false;
        for v in self.reviews_view(c)? {
            approved = approved
                || v.verdict == Verdict::Approve
                    && !v.dismissed
                    && v.revision >= c.revision
                    && v.reviewer.kind == ReviewerKind::User
                    && !(second && asker_name.as_deref() == Some(v.reviewer.name.as_str()))
                    && self.person_writes(&v.reviewer.name, r)?;
        }
        if approved {
            return Ok(None);
        }
        let msg = match (second, asker_name) {
            (true, Some(a)) => format!("Written by {handle}: a person with write access must approve it, and not @{a}, who asked for it."),
            _ => format!("Written by {handle}: a person with write access must approve it."),
        };
        Ok(Some(Blocker::new("bot_authored", msg)))
    }

    /// Whether the person named `name` may write `r` now.
    fn person_writes(&self, name: &str, r: &RepoRow) -> Result<bool> {
        let Some(o) = self.db.owner(name)? else { return Ok(false) };
        Ok(self.person_caller(&o.id)?.is_some_and(|c| Code::permission_on(&c, r) >= Some(RepoPermission::Write)))
    }
}
