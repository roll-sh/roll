//! The other ways a bot is asked (docs/code/bots.md §5.3–§5.5): an issue delegated to it, a
//! review requested of it, and a failed check on a change it wrote. Each queues its turn in the
//! same write as what caused it ([`queue_turn`]: the session, its tracking comment, the turn and
//! its `bot_inbox` row), and the bot owner's engine is woken after the commit.

use super::comments::{Kept, QUEUED, bot_author, comment_value, emit_comments, event};
use super::turn::stop_on;
use super::{BotCaller, BotRow, bot_by_handle, bot_by_id};
use crate::db::now;
use crate::model::{Change, Check, CheckStatus, OwnerKind, RepoRow, WorkItem, WorkPerson};
use crate::review::{Reviewer, ReviewerKind};
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result, new_id};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Failed runs of one check in a row that a bot tries to fix (§5.5); the next opens a request.
pub(crate) const CHECK_TRIES: i64 = 3;
/// The most of a check's summary a check turn carries.
const CHECK_TAIL: usize = 16 << 10;

/// A turn an event asks of a bot, queued inside the event's own write.
pub(crate) struct Queue<'a> {
    pub bot: &'a BotRow,
    /// `change` or `work`; `chat` for an answer in a person's chat (its subject is the person).
    pub kind: &'a str,
    pub subject: &'a str,
    pub repo: &'a RepoRow,
    /// The turn's origin, and its inbox row's kind: `delegate`, `review`, `check`.
    pub origin: &'a str,
    pub asked_by: Option<&'a str>,
    pub principal: &'a str,
    pub attended: bool,
    pub message: &'a str,
    /// The source's id: the same key adds nothing (a re-run write, a repeated event).
    pub key: &'a str,
}

/// What [`queue_turn`] did.
pub(crate) struct Queued {
    pub session: String,
    pub new: bool,
    pub kept: Vec<Kept>,
}

/// Inside a write: the bot's open session on the subject (opened with its tracking comment when
/// there is none), a queued turn keyed `q.key`, and its inbox row.
pub(crate) fn queue_turn(code: &Code, c: &Conn<'_>, promised: &mut Promises, q: &Queue<'_>) -> code_sql::Result<Queued> {
    if let Some((turn, session)) = c.query_row("SELECT id, session_id FROM bot_turns WHERE key = ?", [q.key], |r| Ok((r.get(0)?, r.get(1)?))).optional()? {
        let _: String = turn;
        return Ok(Queued { session, new: false, kept: vec![] });
    }
    let t = now();
    let open: Option<(String, Option<String>)> = c
        .query_row("SELECT id, tracking FROM bot_sessions WHERE bot_id = ? AND subject_kind = ? AND subject_id = ? AND open = 1", params![q.bot.id, q.kind, q.subject], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let has_open = open.is_some();
    let (session, has_tracking) = match open {
        Some((s, tc)) => (s, tc.is_some()),
        None => {
            let s = new_id("bss");
            c.execute(
                "INSERT INTO bot_sessions (id, bot_id, subject_kind, subject_id, repo_id, started_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![s, q.bot.id, q.kind, q.subject, q.repo.id, q.principal, t, t],
            )?;
            (s, false)
        }
    };
    let mut kept = Vec::new();
    // A chat has no tracking comment: its turns are the conversation.
    if !has_tracking && q.kind != "chat" {
        let tracking = new_id("cmt");
        c.execute(
            "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, created_at) VALUES (?, ?, ?, ?, ?, ?, 1, '[]', ?)",
            params![tracking, q.kind, q.subject, q.repo.id, q.bot.id, QUEUED, t],
        )?;
        c.execute("UPDATE bot_sessions SET tracking = ? WHERE id = ?", params![tracking, session])?;
        let v = comment_value(&tracking, q.kind, q.subject, &q.repo.full_name(), bot_author(code, q.bot, Some(&q.repo.owner_id)), QUEUED, true, json!([]), t, None);
        let e = event("created", &v);
        promised.promise(c, &q.repo.id, "comment", &tracking, Some(&e))?;
        kept.push(Kept::Comment(q.repo.id.clone(), e));
    }
    let turn = new_id("btn");
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [session.as_str()], |r| r.get(0))?;
    c.execute(
        "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
        params![turn, session, seq, q.key, q.origin, q.asked_by, q.principal, q.attended as i64, q.message, q.bot.model, t],
    )?;
    crate::mcp_flow::hand(c, &turn)?;
    c.wake("roll_automations");
    c.execute(
        "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (key) DO NOTHING",
        params![q.bot.owner_id, q.bot.id, q.key, q.origin, json!({ "session": session, "turn": turn, "subject": { "kind": q.kind, "id": q.subject, "repo": q.repo.id } }).to_string(), t],
    )?;
    c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, session])?;
    kept.extend(super::events::turn(c, promised, &session, if has_open { "turn.queued" } else { "session.opened" }, Some(&turn))?);
    Ok(Queued { session, new: true, kept })
}

/// `WorkItem.assignee` / `.delegate` from what's stored: a bot by its id (`owner/handle` when it
/// isn't the repo owner's), a person by their owner id. `None` when it's gone.
pub(crate) fn work_person(db: &code_sql::Db, id: &str, repo_owner: Option<&str>) -> code_sql::Result<Option<WorkPerson>> {
    if id.starts_with("bot_") {
        let Some(b) = bot_by_id(db, id)? else { return Ok(None) };
        let name = if repo_owner == Some(b.owner_id.as_str()) {
            b.handle.clone()
        } else {
            let owner: String = db.query_row("SELECT name FROM owners WHERE id = ?", [b.owner_id.as_str()], |r| r.get(0)).optional()?.unwrap_or_default();
            format!("{owner}/{}", b.handle)
        };
        return Ok(Some(WorkPerson { kind: "bot", id: b.id, name, display_name: b.display_name }));
    }
    let row: Option<(String, Option<String>)> = db.query_row("SELECT name, display_name FROM owners WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    Ok(row.map(|(name, display)| WorkPerson { kind: "person", id: id.to_string(), display_name: display.filter(|d| !d.is_empty()).unwrap_or_else(|| name.clone()), name }))
}

/// [`work_person`] of several ids, by id.
pub(crate) fn work_people(db: &code_sql::Db, ids: &[&str], repo_owner: Option<&str>) -> code_sql::Result<HashMap<String, WorkPerson>> {
    let mut out = HashMap::new();
    let (bots, people): (Vec<&str>, Vec<&str>) = ids.iter().partition(|id| id.starts_with("bot_"));
    for id in bots {
        out.extend(work_person(db, id, repo_owner)?.map(|p| (id.to_string(), p)));
    }
    for (list, args) in crate::change_reads::in_lists(&people) {
        out.extend(db.query(&format!("SELECT id, name, display_name FROM owners WHERE id IN ({list})"), args, |r| {
            let (id, name, display): (String, String, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?);
            Ok((id.clone(), WorkPerson { kind: "person", id, display_name: display.filter(|d| !d.is_empty()).unwrap_or_else(|| name.clone()), name }))
        })?);
    }
    Ok(out)
}

fn not_a_bot(who: &str) -> Error {
    Error::Coded(400, "not_a_bot", format!("{who:?} isn't a bot here: name one by its id, its handle, or owner/handle."))
}

/// The bot `who` names, from where `r` is: its id, `owner/handle`, or a handle of `r`'s owner.
pub(crate) fn named_bot(code: &Code, r: &RepoRow, who: &str) -> Result<Option<BotRow>> {
    let who = who.trim().trim_start_matches('@');
    if who.starts_with("bot_") {
        return Ok(bot_by_id(code.db.sql(), who)?);
    }
    let (owner_id, handle) = match who.split_once('/') {
        Some((o, h)) => match code.db.owner(o)? {
            Some(o) => (o.id, h),
            None => return Ok(None),
        },
        None => (r.owner_id.clone(), who),
    };
    Ok(bot_by_handle(code.db.sql(), &owner_id, &handle.to_ascii_lowercase())?)
}

impl Code {
    /// `PATCH /v1/code/work/{id}`'s `assignee` and `delegate` (§5.3), in one write: the columns, the
    /// previous delegate's session stopped, and a new delegate's session and `delegate` turn. The
    /// assignee is the person who answers for the issue; delegating without one makes it the
    /// caller. A bot only delegates as a lead, the children of its approved goal (§5.7, 4), and
    /// then the goal's approver asks; delegating a goal to a lead opens the goal (§5.7, 1).
    pub(crate) async fn assign_work(&self, caller: &Caller, r: &RepoRow, w: &WorkItem, patch: &Value) -> Result<()> {
        let to_itself = |b: &BotCaller| -> Result<bool> {
            let Some(who) = patch.get("delegate").and_then(Value::as_str) else { return Ok(false) };
            Ok(named_bot(self, r, who)?.is_some_and(|d| d.id == b.bot.id) && self.db.sql().read(|c| super::goals::parent_of(c, &w.id))?.is_none())
        };
        let handout = match caller.bot() {
            Some(b) if !b.bot.can_lead || patch.get("assignee").is_some() || patch.get("delegate").is_none() => {
                return Err(Error::Coded(403, "cannot_summon", "A bot doesn't assign or delegate issues: a person does, or a goal's lead hands out its issues.".into()));
            }
            // A lead takes a goal from its chat (§5.11).
            Some(b) if to_itself(b)? => Some(self.lead_takes_goal(caller, r, w)?),
            Some(_) => Some(self.lead_handout(caller, w, patch.get("delegate").is_some_and(Value::is_string))?),
            None => None,
        };
        let me = match caller {
            Caller::Owner { id, .. } if self.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Some(id.clone()),
            _ => None,
        };
        // The assignee: a person who can read the repo, or nobody.
        let assignee: Option<Option<String>> = match patch.get("assignee") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(name)) => {
                let name = name.trim().trim_start_matches('@');
                let o = self.db.owner(name)?.filter(|o| o.kind == OwnerKind::User).ok_or_else(|| Error::Invalid(format!("assignee {name:?} isn't a person")))?;
                if !self.person_caller(&o.id)?.is_some_and(|c| Code::can_read(&c, r)) {
                    return Err(Error::Invalid(format!("@{} can't see {}", o.name, r.full_name())));
                }
                Some(Some(o.id))
            }
            Some(_) => return Err(Error::Invalid("assignee is a person's name, or null".into())),
        };
        let delegate: Option<Option<BotRow>> = match patch.get("delegate") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(who)) => Some(Some(named_bot(self, r, who)?.ok_or_else(|| not_a_bot(who))?)),
            Some(_) => return Err(Error::Invalid("delegate is a bot (its id, handle or owner/handle), or null".into())),
        };
        // A new delegate is asked by the caller, within the caller's rights.
        let ask = match &delegate {
            Some(Some(bot)) if w.delegate_id.as_deref() != Some(bot.id.as_str()) => {
                let a = match &handout {
                    Some(h) => super::sessions::Asker { by: h.by.clone(), principal: h.principal.clone(), attended: h.attended },
                    None => super::sessions::asker(self, caller, bot)?,
                };
                let rights = self.bot_caller_with(bot.clone(), None, Some(a.principal.clone()))?;
                if rights.permission_on(r).is_none() {
                    return Err(Error::Coded(403, "cannot_summon", format!("@{} has no access to {} within your rights.", bot.handle, r.full_name())));
                }
                Some(a)
            }
            _ => None,
        };
        let assignee = match (&assignee, &ask) {
            (None, Some(a)) if w.assignee_id.is_none() => Some(Some(me.clone().unwrap_or_else(|| a.principal.clone()))),
            _ => assignee,
        };
        let key = format!("delegate:{}:{}", w.id, new_id("dlg"));
        // Who an assignment's inbox row says did it: the bot asking, or the person.
        let actor = caller.bot().map(|b| b.bot.id.clone()).or_else(|| me.clone());
        let answers = |id: &Option<String>| id.as_deref().map(|i| self.owner_name_of(i));
        let mut promised = Promises::default();
        let (stopped, queued, stop_kept) = self.db.sql().write(|c| -> code_sql::Result<(Option<String>, Option<Queued>, Vec<Kept>)> {
            let mut stop_kept = Vec::new();
            let t = now();
            if let Some(a) = &assignee {
                c.execute("UPDATE work_items SET assignee = ?, updated_at = ? WHERE id = ?", params![a, t, w.id])?;
            }
            // A person given the issue by someone else hears about it (their inbox).
            if let (Some(Some(to)), Some(by)) = (&assignee, &actor)
                && w.assignee_id.as_deref() != Some(to.as_str())
                && to != by
            {
                crate::inbox::put(c, to, "assigned", "work", &w.id, &r.id, by, None)?;
            }
            let Some(d) = &delegate else { return Ok((None, None, stop_kept)) };
            let new_id = d.as_ref().map(|b| b.id.clone());
            let old: Option<String> = c.query_row("SELECT delegate FROM work_items WHERE id = ?", [w.id.as_str()], |r| r.get(0))?;
            if old == new_id {
                return Ok((None, None, stop_kept));
            }
            c.execute("UPDATE work_items SET delegate = ?, updated_at = ? WHERE id = ?", params![new_id, t, w.id])?;
            // Clearing or changing the delegate stops the previous one's session here (§5.9).
            let mut stopped = None;
            if let Some(old) = &old
                && let Some(s) = c.query_row("SELECT id FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'work' AND subject_id = ? AND open = 1", params![old, w.id], |r| r.get::<_, String>(0)).optional()?
            {
                let by = me.clone().or_else(|| handout.as_ref().map(|h| h.by.clone())).unwrap_or_else(|| super::OPERATOR.to_string());
                stop_on(c, &mut promised, &mut stop_kept, &s, &by)?;
                stopped = Some(s);
            }
            let (Some(bot), Some(a)) = (d, &ask) else { return Ok((stopped, None, stop_kept)) };
            let who: Option<String> = c.query_row("SELECT assignee FROM work_items WHERE id = ?", [w.id.as_str()], |r| r.get(0))?;
            let reviewer = answers(&who).unwrap_or_else(|| self.owner_name_of(&a.principal));
            let parent = super::goals::parent_of(c, &w.id)?;
            let goal = bot.can_lead && parent.is_none();
            let mut message = if goal {
                let base: i64 = c.query_row("SELECT COALESCE(MAX(rev), 0) FROM work_plans WHERE work_id = ?", [w.id.as_str()], |r| r.get(0))?;
                format!(
                    "Goal #{n} is delegated to you to lead; @{reviewer} answers for it. Plan it: read the issue, the code and the other issues, then write the plan \
                     with `update_work_plan` (base_rev {base}): its text, the child issues with their bot, acceptance criteria and `after`, and `budget_usd`. \
                     @{reviewer} approves it or asks for changes; you make no issue before it's approved.",
                    n = w.number
                )
            } else {
                format!(
                    "Issue #{n} is delegated to you; @{reviewer} answers for it. Do it on your branch: push your work, open a change for it with `create_change` \
                     (its `work` is #{n}, so it's linked to the issue), then ask @{reviewer} for a review with `request_review`. Your report says what changed and what's left.",
                    n = w.number
                )
            };
            if parent.is_some()
                && let Some(criteria) = super::goals::acceptance_text(c, &w.id)?
            {
                message.push_str(&format!("\n\nIt's done when (its acceptance criteria):\n{criteria}"));
            }
            let q = Queue { bot, kind: "work", subject: &w.id, repo: r, origin: "delegate", asked_by: Some(&a.by), principal: &a.principal, attended: a.attended, message: &message, key: &key };
            let queued = queue_turn(self, c, &mut promised, &q)?;
            if goal {
                super::goals::open_goal(c, &w.id, &bot.id, &queued.session)?;
            }
            Ok((stopped, Some(queued), stop_kept))
        })?;
        emit_comments(self, &mut promised, stop_kept);
        let mut owners: Vec<String> = Vec::new();
        if let Some(s) = &stopped {
            if let Ok(o) = self.db.sql().query_row("SELECT b.owner_id FROM bot_sessions s JOIN bots b ON b.id = s.bot_id WHERE s.id = ?", [s.as_str()], |r| r.get::<_, String>(0)) {
                owners.push(o);
            }
            self.push_bot_session(s);
        }
        if let Some(q) = queued {
            emit_comments(self, &mut promised, q.kept);
            if let Some(Some(b)) = &delegate {
                owners.push(b.owner_id.clone());
            }
            self.push_bot_session(&q.session);
        }
        owners.dedup();
        for o in owners {
            self.wake_automations(&o);
        }
        Ok(())
    }

    /// A review requested of a bot (§5.4): the request and the bot's `review` turn in one write.
    /// `None` when `reviewer` names no bot (an agent token's name: a plain request, as before).
    pub(crate) fn request_bot_review(&self, caller: &Caller, r: &RepoRow, c: &Change, reviewer: &Reviewer, required: bool) -> Result<Option<()>> {
        if reviewer.kind != ReviewerKind::Agent {
            return Ok(None);
        }
        let Some(bot) = named_bot(self, r, &reviewer.name)? else { return Ok(None) };
        let a = super::sessions::asker(self, caller, &bot)?;
        let rights = self.bot_caller_with(bot.clone(), None, Some(a.principal.clone()))?;
        if rights.permission_on(r).is_none() {
            return Err(Error::Coded(403, "cannot_summon", format!("@{} has no access to {}.", bot.handle, r.full_name())));
        }
        let as_reviewer = Reviewer::agent(&bot.handle);
        let how = if c.trusted {
            "Read its diff with `get_change` and `compare` (you may check its head out to run its tests)."
        } else {
            "It comes from outside the repo: read its diff through the API only (`get_change`, `compare`). Don't check it out and don't run anything from it."
        };
        let message = format!(
            "Review change #{n}. {how} Then submit one review with `review`: `comment` or `request_changes`, with threads on the lines that need them. \
             You never approve: a person does.",
            n = c.number
        );
        let key = format!("review:{}:{}:{}", c.id, bot.id, c.head);
        let mut promised = Promises::default();
        let q = self.db.sql().write(|w| -> code_sql::Result<Queued> {
            w.execute(
                "INSERT INTO review_requests (change_id, reviewer_kind, reviewer_name, reviewer_app, head, required, requested_at) \
                 VALUES (?, ?, ?, '', ?, ?, ?) ON CONFLICT (change_id, reviewer_kind, reviewer_name, reviewer_app, head) DO UPDATE SET \
                 required = CASE WHEN excluded.required > review_requests.required THEN excluded.required ELSE review_requests.required END, \
                 done_at = NULL, requested_at = excluded.requested_at",
                params![c.id, as_reviewer.kind.as_str(), as_reviewer.name, c.head, required, now()],
            )?;
            let q = Queue { bot: &bot, kind: "change", subject: &c.id, repo: r, origin: "review", asked_by: Some(&a.by), principal: &a.principal, attended: a.attended, message: &message, key: &key };
            queue_turn(self, w, &mut promised, &q)
        })?;
        if q.new {
            emit_comments(self, &mut promised, q.kept);
            self.wake_automations(&bot.owner_id);
            self.push_bot_session(&q.session);
        }
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(Some(()))
    }
}

/// Inside the write that records checks on `change_id` at `head` (§5.5): every open
/// session of a bot that wrote `head`, with `fix_checks` on, on the change or its branch. A
/// finished check's success clears the count; a failure on a head not counted yet counts, queues an unattended
/// `check` turn while there have been at most [`CHECK_TRIES`], and on the next one opens the
/// bot's `blocked` request instead. The bot owners to wake.
pub(crate) fn on_checks(c: &Conn<'_>, promised: &mut Promises, change_id: &str, head: &str, checks: &[Check]) -> code_sql::Result<(Vec<String>, Vec<Kept>)> {
    let ended: Vec<&Check> = checks.iter().filter(|k| matches!(k.status, CheckStatus::Success | CheckStatus::Failure)).collect();
    if ended.is_empty() {
        return Ok((vec![], vec![]));
    }
    let change: Option<(String, Option<String>, i64)> =
        c.query_row("SELECT repo_id, branch, number FROM changes WHERE id = ?", [change_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((repo_id, branch, number)) = change else { return Ok((vec![], vec![])) };
    // (session, bot, its owner, handle, started_by, fix_checks, tracking)
    type Waking = (String, String, String, String, String, i64, Option<String>);
    let sessions: Vec<Waking> = c.query(
        "SELECT s.id, s.bot_id, b.owner_id, b.handle, s.started_by, b.fix_checks, s.tracking FROM bot_sessions s JOIN bots b ON b.id = s.bot_id \
         WHERE s.open = 1 AND s.repo_id = ? AND ((s.subject_kind = 'change' AND s.subject_id = ?) OR (s.branch IS NOT NULL AND s.branch = ?)) \
         AND EXISTS (SELECT 1 FROM bot_written w WHERE w.repo_id = s.repo_id AND w.changeset = ? AND w.bot_id = s.bot_id)",
        params![repo_id, change_id, branch, head],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    )?;
    let (mut wake, mut kept) = (Vec::new(), Vec::new());
    for (k, (session, bot_id, owner_id, handle, started_by, fix_checks, _)) in ended.into_iter().flat_map(|k| sessions.iter().cloned().map(move |s| (k, s))) {
        let (name, status, summary) = (k.name.as_str(), k.status, k.summary.as_deref());
        c.execute("UPDATE bot_sessions SET change_id = ? WHERE id = ? AND change_id IS NULL", params![change_id, session])?;
        if status == CheckStatus::Success {
            c.execute("DELETE FROM bot_checks WHERE session_id = ? AND name = ?", params![session, name])?;
            continue;
        }
        if fix_checks == 0 {
            continue;
        }
        let counted: Option<(i64, String)> = c.query_row("SELECT fails, head FROM bot_checks WHERE session_id = ? AND name = ?", params![session, name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if counted.as_ref().is_some_and(|(_, h)| h == head) {
            continue;
        }
        let fails = counted.map_or(0, |(f, _)| f) + 1;
        c.execute(
            "INSERT INTO bot_checks (session_id, name, fails, head) VALUES (?, ?, ?, ?) ON CONFLICT (session_id, name) DO UPDATE SET fails = excluded.fails, head = excluded.head",
            params![session, name, fails, head],
        )?;
        let at = now();
        let tail = summary.map(|s| tail(s, CHECK_TAIL)).unwrap_or("(the check said nothing)");
        if fails > CHECK_TRIES {
            // It stops trying: a `blocked` request for the people who asked (§5.5, 4).
            let last = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            let last: String = last.chars().take(300).collect();
            let text = format!("I couldn't get `{name}` green after {CHECK_TRIES} tries. Last error: {last}");
            let payload = json!({ "title": format!("@{handle} is blocked on `{name}`"), "body": text, "options": [], "data": { "check": name, "change": change_id, "head": head } });
            kept.extend(super::requests::open(c, promised, &session, None, "blocked", Some(&started_by), &payload, None, None, &format!("blocked:{session}:{name}:{head}"))?);
            wake.push(owner_id);
            continue;
        }
        // The principal: whoever asked last (§5.5, 2). Unattended, it acts on roll's platform as
        // them only when that's a person (§5.14): never as the operator.
        let last: Option<(String, String)> = c
            .query_row("SELECT id, principal FROM bot_turns WHERE session_id = ? ORDER BY seq DESC LIMIT 1", [session.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (last, principal) = match last {
            Some((id, p)) => (Some(id), p),
            None => (None, started_by),
        };
        let message = format!(
            "The check `{name}` failed on change #{number} at {head} (try {fails} of {CHECK_TRIES}). Push a fix to the same branch. Its output's tail, as the check reported it:\n\n{tail}"
        );
        let key = format!("check:{change_id}:{name}:{head}");
        let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [session.as_str()], |r| r.get(0))?;
        let turn = new_id("btn");
        let model: Option<String> = c.query_row("SELECT model FROM bots WHERE id = ?", [bot_id.as_str()], |r| r.get(0))?;
        let n = c.execute(
            "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) \
             VALUES (?, ?, ?, ?, 'check', NULL, ?, 0, ?, ?, 'queued', ?) ON CONFLICT (key) DO NOTHING",
            params![turn, session, seq, key, principal, message, model, at],
        )?;
        if n == 0 {
            continue;
        }
        // Never wider than what asked the turn before it (§5.14).
        if let Some(last) = &last {
            crate::mcp_flow::copy_within(c, last, &turn)?;
        }
        c.wake("roll_automations");
        c.execute(
            "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'check', ?, ?) ON CONFLICT (key) DO NOTHING",
            params![owner_id, bot_id, key, json!({ "session": session, "turn": turn, "check": name }).to_string(), at],
        )?;
        c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![at, session])?;
        kept.extend(super::events::turn(c, promised, &session, "turn.queued", Some(&turn))?);
        wake.push(owner_id);
    }
    Ok((wake, kept))
}

/// The end of `text`, at most `max` bytes, cut on a character.
fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = text.len() - max;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}
