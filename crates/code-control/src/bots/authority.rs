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
use code_sql::{OptionalExtension, ValueRef, params};
use code_store::ChangesetId;
use std::collections::{BinaryHeap, HashMap, HashSet};

/// The most changesets of a change's own that the blocker looks through for a bot's.
const WALK: usize = crate::review::MAX_MERGE_BASE_WALK;
/// In place of the bot of a change that has more, in a repo bots write in: whether a bot wrote one isn't told, so it's held.
const UNTOLD: &str = "";

/// What a walk through a change's own changesets found.
#[derive(Clone)]
enum Found {
    Nobody,
    /// The newest one that a bot wrote, and the bot.
    Bot(ChangesetId, String),
    /// Nobody's among the newest [`WALK`], and there are more.
    More,
}

/// What was found of a head, kept until it can have changed ([`Code::still`]).
#[derive(Clone)]
pub(crate) struct Walked {
    onto: Option<ChangesetId>,
    notes: i64,
    found: Found,
}

/// A walk down what a head has and `onto` hasn't, newest first by generation: a changeset comes after all that have it as a parent.
struct Walk<'a> {
    code: &'a Code,
    repo: &'a str,
    onto: Option<ChangesetId>,
    /// Those known to have no bot's in them or below.
    clean: &'a mut HashSet<ChangesetId>,
    queue: BinaryHeap<(u64, ChangesetId)>,
    seen: HashSet<ChangesetId>,
    /// Those `onto` has by a merge: not the change's, nor is anything below them.
    theirs: HashSet<ChangesetId>,
    walked: Vec<ChangesetId>,
    ahead: code_store::Ahead,
}

impl Walk<'_> {
    fn generation(&self, id: &ChangesetId) -> Result<u64> {
        Ok(self.code.store.meta(self.repo, id)?.map_or(0, |m| m.generation))
    }

    /// The next `most` of them, in one question for every 200. `None`: there's more to walk.
    fn part(&mut self, most: usize) -> Result<Option<Found>> {
        let (store, repo) = (&self.code.store, self.repo);
        let mut some = Vec::new();
        while some.len() < most
            && let Some((_, id)) = self.queue.pop()
        {
            if self.clean.contains(&id) || self.onto.map_or(Ok(false), |onto| store.is_fp_ancestor(repo, &id, &onto))? {
                continue;
            }
            let parents = store.parents_ahead(repo, &id, &mut self.ahead)?;
            if self.theirs.contains(&id) {
                self.theirs.extend(parents);
                continue;
            }
            for p in &parents {
                if self.seen.insert(*p) {
                    self.queue.push((self.generation(p)?, *p));
                }
            }
            some.push((id, parents));
        }
        if some.is_empty() {
            self.clean.extend(self.walked.drain(..));
            return Ok(Some(Found::Nobody));
        }
        let ids: Vec<String> = some.iter().map(|(id, _)| crate::cs_id(id)).collect();
        let mut wrote: HashMap<String, String> = HashMap::new();
        for (list, mut args) in crate::change_reads::in_lists(&ids) {
            args.push(repo.to_string());
            wrote.extend(self.code.db.sql().query(&format!("SELECT changeset, bot_id FROM bot_written WHERE changeset IN ({list}) AND repo_id = ?"), args, |row| Ok((row.get(0)?, row.get(1)?)))?);
        }
        for ((id, parents), cs) in some.into_iter().zip(ids) {
            self.walked.push(id);
            if let Some(bot) = wrote.remove(&cs).filter(|_| !self.theirs.contains(&id)) {
                // (That branch may be far ahead of it.)
                if !self.onto.map_or(Ok(false), |onto| steps::aside(|| store.is_ancestor(repo, &id, &onto)))? {
                    return Ok(Some(Found::Bot(id, bot)));
                }
                self.theirs.insert(id);
            }
            if self.theirs.contains(&id) {
                self.theirs.extend(parents);
            }
        }
        Ok((self.walked.len() > WALK).then_some(Found::More))
    }
}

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

    /// Note that a bot pushed or wrote `changesets` in `repo_id` (the blocker reads it), all of them or none.
    /// Before they're anywhere they can land from: without the note they aren't written.
    pub(crate) fn note_bot_writes(&self, repo_id: &str, changesets: &[String], bot_id: &str) -> Result<()> {
        const ROWS: usize = 200;
        if changesets.is_empty() {
            return Ok(());
        }
        let at = now();
        self.db.sql().write(|c| {
            for some in changesets.chunks(ROWS) {
                let rows = vec!["(?, ?, ?, ?)"; some.len()].join(", ");
                let args = some.iter().flat_map(|cs| [ValueRef::Text(repo_id), ValueRef::Text(cs), ValueRef::Text(bot_id), ValueRef::Int(at)]).collect::<Vec<_>>();
                c.execute(&format!("INSERT INTO bot_written (repo_id, changeset, bot_id, at) VALUES {rows} ON CONFLICT (repo_id, changeset) DO NOTHING"), args)?;
            }
            c.execute("INSERT INTO bot_notes (repo_id, n) VALUES (?, 1) ON CONFLICT (repo_id) DO UPDATE SET n = bot_notes.n + 1", [repo_id])?;
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Note that a bot opens `change` (`None`), or gives it this head: before it has it. Whose its changesets are is another matter:
    /// naming somebody's makes none of them the bot's, in whatever other change they are.
    pub(crate) fn note_bot_move(&self, change: &str, head: Option<&str>, bot_id: &str) -> Result<()> {
        self.db.sql().write(|c| {
            c.execute("INSERT INTO bot_moved (change_id, head, bot_id, at) VALUES (?, ?, ?, ?) ON CONFLICT (change_id, head) DO NOTHING", params![change, head.unwrap_or_default(), bot_id, now()])
        })?;
        Ok(())
    }

    /// Say it in the audit log of the org it was in.
    pub(crate) fn audit_bot_write(&self, repo_id: &str, changeset: &str, bot_id: &str) {
        // A person's own bot writing in an org's repo is in the org's audit log (§4.7).
        let repo = self.db.repo_by_id(repo_id).ok().flatten().map(|r| r.full_name());
        super::assistant::audit_repo(self, bot_id, repo_id, None, "pushed", serde_json::json!({ "repo": repo, "changeset": changeset }));
    }

    /// The bot that opened `c` or gave it a head, or that wrote one of its own changesets ([`bot_among`](Self::bot_among)).
    pub(crate) fn bot_in(&self, r: &RepoRow, c: &Change) -> Result<Option<String>> {
        let revisions = HashMap::from([(c.head.clone(), self.store.resolve(&r.id, &c.head)?)]);
        Ok(self.bots_in(r, &[c], &revisions, self.head(r)?)?.remove(&c.id))
    }

    /// [`bot_in`](Self::bot_in) of several changes, by change, with their heads resolved, and the default branch's head.
    pub(crate) fn bots_in(&self, r: &RepoRow, changes: &[&Change], revisions: &HashMap<String, Option<ChangesetId>>, main: Option<ChangesetId>) -> Result<HashMap<String, String>> {
        let mut bots: HashMap<String, String> = HashMap::new();
        let heads: HashMap<&str, &str> = changes.iter().map(|c| (c.id.as_str(), c.head.as_str())).collect();
        for (list, args) in crate::change_reads::in_lists(&changes.iter().map(|c| c.id.clone()).collect::<Vec<_>>()) {
            let moved: Vec<(String, String, String)> = self.db.sql().query(&format!("SELECT change_id, head, bot_id FROM bot_moved WHERE change_id IN ({list})"), args, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            bots.extend(moved.into_iter().filter(|(id, head, _)| head.is_empty() || heads.get(id.as_str()) == Some(&head.as_str())).map(|(id, _, bot)| (id, bot)));
        }
        // Most repos hold no changeset a bot wrote: then there's nothing to walk. Every GitHub
        // sync checks each open change's blockers, and the walk reads a changeset a step.
        let notes: Option<i64> = self
            .db
            .sql()
            .query_row("SELECT COALESCE((SELECT n FROM bot_notes WHERE repo_id = ?), 0) FROM bot_written WHERE repo_id = ? LIMIT 1", params![r.id, r.id], |row| row.get(0))
            .optional()?;
        let Some(notes) = notes else { return Ok(bots) };
        // (What's found to have none, by the branch it's into: changes of one list share much of their history.)
        let mut clean: HashMap<Option<ChangesetId>, HashSet<ChangesetId>> = HashMap::new();
        for c in changes {
            let Some(head) = revisions.get(&c.head).copied().flatten().filter(|_| !bots.contains_key(&c.id)) else { continue };
            let onto = match &c.base_branch {
                Some(b) => self.store.get_ref(&r.id, &format!("refs/heads/{b}"))?.or(main),
                None => main,
            };
            let key = (r.id.clone(), head);
            let found = match self.bot_walks.get(&key) {
                Some(w) if self.still(&r.id, &w, onto, notes)? => w.found,
                _ => self.bot_among(&r.id, head, onto, clean.entry(onto).or_default())?,
            };
            if let Some(bot) = match &found {
                Found::Nobody => None,
                Found::Bot(_, bot) => Some(bot.clone()),
                Found::More => Some(UNTOLD.into()),
            } {
                bots.insert(c.id.clone(), bot);
            }
            self.bot_walks.put(key, Walked { onto, notes, found });
        }
        Ok(bots)
    }

    /// Whether what a walk found holds with `onto` where it is now and as many `notes` as there are. A head's history never changes:
    /// only what's noted of it does, and what the branch it's into has, which grows when that moves on.
    fn still(&self, repo: &str, w: &Walked, onto: Option<ChangesetId>, notes: i64) -> Result<bool> {
        let (Some(was), Some(now)) = (w.onto, onto) else { return Ok(w.onto == onto && w.notes == notes) };
        Ok(match &w.found {
            Found::Bot(cs, _) => was == now || self.store.is_fp_ancestor(repo, &was, &now)? && !self.got(repo, cs, was, now)?,
            Found::Nobody => w.notes == notes && self.store.is_fp_ancestor(repo, &was, &now)?,
            Found::More => w.notes == notes && was == now,
        })
    }

    /// Whether a branch that moved on from `was`, which didn't have `cs`, has it at `now`: only what came since is looked through.
    fn got(&self, repo: &str, cs: &ChangesetId, was: ChangesetId, now: ChangesetId) -> Result<bool> {
        let least = self.store.meta(repo, cs)?.map_or(0, |m| m.generation);
        steps::aside(|| {
            let (mut next, mut seen, mut ahead) = (vec![now], HashSet::from([now]), code_store::Ahead::default());
            while let Some(id) = next.pop() {
                if id == *cs {
                    return Ok(true);
                }
                if self.store.meta(repo, &id)?.is_none_or(|m| m.generation <= least) || self.store.is_fp_ancestor(repo, &id, &was)? {
                    continue;
                }
                next.extend(self.store.parents_ahead(repo, &id, &mut ahead)?.into_iter().filter(|p| seen.insert(*p)));
            }
            Ok(false)
        })
    }

    /// The bot that wrote one of the changesets `head` has, by whatever parent, and `onto`, the branch it's into, hasn't: the newest
    /// such. Where the change left that branch as its record says (`Change::base`) doesn't count: far from it, or with no history in
    /// common, that's only its head's parent.
    fn bot_among(&self, repo: &str, head: ChangesetId, onto: Option<ChangesetId>, clean: &mut HashSet<ChangesetId>) -> Result<Found> {
        let mut walk = Walk { code: self, repo, onto, clean, queue: BinaryHeap::new(), seen: HashSet::from([head]), theirs: HashSet::new(), walked: Vec::new(), ahead: code_store::Ahead::default() };
        walk.queue.push((walk.generation(&head)?, head));
        // Nearly every change is through with its first part. A long one goes on aside: it computes for longer than a runtime thread may.
        if let Some(found) = walk.part(50)? {
            return Ok(found);
        }
        steps::aside(|| {
            let mut most = 100;
            loop {
                if let Some(found) = walk.part(most)? {
                    return Ok(found);
                }
                most = (most * 2).min(400);
            }
        })
    }

    /// `rebased` is `c` replayed onto `onto`: its changesets are new ones, and what a bot had a part in stays so. Whoever asked for it,
    /// a bot too, wrote none of it.
    pub(crate) fn note_replayed(&self, r: &RepoRow, c: &Change, rebased: ChangesetId, onto: ChangesetId) -> Result<()> {
        let Some(bot) = self.bot_in(r, c)? else { return Ok(()) };
        let (mut own, mut next) = (Vec::new(), Some(rebased));
        while let Some(id) = next.filter(|id| *id != onto) {
            own.push(crate::cs_id(&id));
            next = self.store.meta(&r.id, &id)?.and_then(|m| m.cs.parents.first().copied());
        }
        self.note_bot_writes(&r.id, &own, &bot)
    }

    /// `owner_bot_settings.second_person` (§4.3) of the repo's owner, read now: the approver
    /// can't be the one who asked.
    fn second_person(&self, owner_id: &str) -> Result<bool> {
        Ok(super::credential::owner_settings(self.db.sql(), owner_id)?.second_person)
    }

    /// `bot_authored` (§4.3): a bot opened `c`, gave it a head or wrote one of its own changesets, and no person with
    /// write access to `r` now has approved it at its current revision.
    pub(crate) fn bot_blocker(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Result<Option<Blocker>> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Ok(None);
        }
        let Some(bot_id) = reads.bot_in(self, r, c)? else { return Ok(None) };
        let untold = bot_id == UNTOLD;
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
            _ if untold => format!("It has more than {WALK} commits of its own, too many to tell whether a bot wrote one: a person with write access must approve it."),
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
