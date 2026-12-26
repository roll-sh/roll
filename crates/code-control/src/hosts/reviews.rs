//! Reviews both ways for repos on hosts other than GitHub (docs/code/reviews.md, "External
//! reviewers"; GitHub's are `github/reviews.rs`). One record, `review/`, whoever wrote it:
//!
//! - In: a host's verdicts (GitLab's approvals, Gitea's and Forgejo's reviews, Bitbucket's
//!   approvals and requests for changes, Azure's votes) become the change's reviews, keyed by the
//!   host's `(source, external_id)`, so a redelivery changes nothing and a person's next verdict
//!   replaces the last. A verdict decides only when its author can push ([`super::trust`]);
//!   anyone else's is kept as a comment. Comments on lines (GitLab's diff notes, Bitbucket's
//!   inline comments) become threads, and replies in a thread roll knows (Azure's too) land in it.
//! - Out: reviews and threads made in roll on a change from a merge request are posted to it as
//!   roll's account: inline threads where the host positions comments, a conversation comment for
//!   the review's text, and the verdict where the host has one for the account. Resolving in roll
//!   resolves on the host where it can (not Gitea's: no API). All through the delivery queue
//!   ([`super::outbox`]), with marks so each part goes once.
//!
//! roll's own account's verdicts and comments coming back are recognised and never counted.

use super::outbox::say;
use crate::change_reads::Reads;
use crate::github::outbox::Failure;
use super::sync::HostSide;
use super::trust;
use crate::model::{Change, RepoRow};
use crate::review::{Origin, Reviewer, Thread, Verdict};
use crate::{Code, Error, Result, cs_id, new_id};
use code_forge::event::{CommentDraft, ReviewDraft};
use code_forge::body::Body;
use code_forge::{ForgeError, Position, Side};
use code_sql::{OptionalExtension, params};

fn change_for(code: &Code, r: &RepoRow, number: u64) -> Result<Option<Change>> {
    match super::ingest::change_by_number(code, &r.id, number)? {
        Some(id) => Ok(Some(code.change_or_404(&id)?)),
        None => Ok(None),
    }
}

/// The revision a host's commit is of the change (0 when it isn't one of its heads), and its
/// changeset.
fn revision_of(code: &Code, r: &RepoRow, c: &Change, sha: Option<&str>) -> Result<(u64, Option<String>)> {
    let Some(sha) = sha else { return Ok((c.revision, Some(c.head.clone()))) };
    let Some(oid) = code_git::ObjectId::from_hex(sha.as_bytes()) else { return Ok((0, None)) };
    let Some(cs) = code.store.changeset_of_git(&r.id, &code_store::Oid(oid.0))? else { return Ok((0, None)) };
    let id = cs_id(&cs);
    if id == c.head {
        return Ok((c.revision, Some(id)));
    }
    let rev: Option<i64> = code
        .db
        .sql()
        .query_row("SELECT revision FROM change_revisions WHERE change_id = ? AND head = ? ORDER BY revision DESC LIMIT 1", params![c.id, id], |r| r.get(0))
        .optional()?;
    Ok((rev.map(|r| r as u64).unwrap_or(0), Some(id)))
}

/// The change's revision and changeset at the host's commit `sha`: a full one, or Bitbucket's 12
/// characters matched against the change's heads. `None` when it isn't one of them.
fn reviewed_head(code: &Code, r: &RepoRow, c: &Change, sha: Option<&str>) -> Result<Option<(u64, String)>> {
    let Some(sha) = sha.map(str::trim).filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit())) else { return Ok(None) };
    if sha.len() >= 40 {
        return Ok(match revision_of(code, r, c, Some(sha))? {
            (rev, Some(id)) if rev > 0 => Some((rev, id)),
            _ => None,
        });
    }
    let short = sha.to_ascii_lowercase();
    let git = |cs: &str| code.store.resolve(&r.id, cs).ok().flatten().and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten()).map(|(g, _)| g.hex());
    if git(&c.head).is_some_and(|g| g.starts_with(&short)) {
        return Ok(Some((c.revision, c.head.clone())));
    }
    let heads: Vec<(i64, String)> = code.db.sql().query("SELECT revision, head FROM change_revisions WHERE change_id = ? ORDER BY revision DESC LIMIT 200", [&c.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(heads.into_iter().find(|(_, h)| git(h).is_some_and(|g| g.starts_with(&short))).map(|(rev, h)| (rev as u64, h)))
}

fn emit_thread(code: &Code, r: &RepoRow, id: &str) -> Result<()> {
    if let Some(th) = code.db.thread(id)? {
        code.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
    }
    Ok(())
}

// ── in ──

/// A verdict from the host. A person's next verdict replaces their last (the last is dismissed,
/// and its key retired); one taken back with nothing said leaves nothing.
pub(crate) async fn review(code: &Code, side: &HostSide, r: &RepoRow, d: ReviewDraft) -> Result<()> {
    let Some(author) = d.author.as_deref().map(str::trim).filter(|a| !a.is_empty()) else { return Ok(()) };
    if trust::is_ours(side, author, d.author_id.as_deref()) {
        return Ok(());
    }
    let Some(c) = change_for(code, r, d.change)? else { return Ok(()) };
    let source = side.remote.kind.as_str();
    let inside = trust::inside(code, side, &r.id, Some(author), d.author_id.as_deref(), d.outside).await;
    let mut verdict = match d.verdict {
        code_forge::Verdict::Approve => Verdict::Approve,
        code_forge::Verdict::RequestChanges => Verdict::RequestChanges,
        code_forge::Verdict::Comment => Verdict::Comment,
    };
    // Only people who can push decide, as on GitHub; everyone else's verdict is a comment.
    if !inside {
        verdict = Verdict::Comment;
    }
    // The head it reviewed, from the host: an older one is a stale review (as on GitHub); one the
    // host didn't name, or roll can't place, decides nothing.
    let (revision, head) = match reviewed_head(code, r, &c, d.head.as_deref())? {
        Some(at) => at,
        None => {
            verdict = Verdict::Comment;
            (0, String::new())
        }
    };
    let existing = code.db.review_by_external(&r.id, source, &d.id)?;
    if let Some(v) = &existing {
        // Unchanged; or unchanged since a person dismissed it in roll, which stands until the
        // host's verdict changes (only roll's own dismissals, of a read that wasn't whole or of a
        // verdict that left the host, give way to the next read).
        if v.verdict == verdict && v.body == d.body && v.head == head && (!v.dismissed || v.dismissed_by.as_deref() != Some("roll")) {
            return Ok(());
        }
        // Retired: a later verdict takes its key.
        code.db.set_review_external(&v.id, &format!("{}#{}", d.id, v.id), v.url.as_deref())?;
        if !v.dismissed {
            code.db.dismiss_review(&v.id, &format!("@{author}"), &format!("replaced on {}", side.remote.kind.display()))?;
        }
    }
    // Taken back with nothing said (an outsider's approval is still kept, as a comment).
    if d.verdict == code_forge::Verdict::Comment && d.body.trim().is_empty() {
        if let Some(v) = existing.and_then(|v| code.db.review(&v.id).ok().flatten()) {
            code.emit(&r.id, "review", serde_json::to_value(&v).unwrap_or_default());
            code.emit_change(&code.change_or_404(&c.id)?);
        }
        return Ok(());
    }
    let reviewer = Reviewer::user(author);
    let mut promised = code.db.insert_review(&crate::review::store::NewReview {
        id: &new_id("rv"),
        change_id: &c.id,
        repo_id: &r.id,
        revision,
        head: &head,
        reviewer: &reviewer,
        verdict,
        body: &d.body,
        source,
        external_id: Some(&d.id),
        url: d.url.as_deref(),
        outside: !inside,
        tells_opener: None,
    })?;
    // A review that's only shown answers nobody's request for one.
    if head == c.head && crate::review::decides(source) {
        code.db.finish_review_requests(&c.id, &reviewer, Some(&c.head))?;
    }
    if let Some(v) = code.db.review_by_external(&r.id, source, &d.id)? {
        code.emit_kept(&mut promised, &r.id, "review", serde_json::to_value(&v).unwrap_or_default());
    }
    code.emit_change(&code.change_or_404(&c.id)?);
    Ok(())
}

/// What a review event said about its author's verdict: which head they gave it on, and that
/// they asked for changes. The verdict itself always comes from a read; the event's is only ever
/// used to tell a request for changes made again from the one a person dismissed in roll (a host
/// with one state per person reads the same for both), so it can add a block and nothing else.
pub(crate) struct Hint {
    pub author: String,
    pub author_id: Option<String>,
    pub head: Option<String>,
    pub asked_for_changes: bool,
}

/// Every person's verdict on merge request `number`, read whole from the host and made roll's
/// ([`match_read`]). A review event on any host is only a reason to call this: its payload's
/// verdict is never applied, so a delivery retried late can't put back what a newer read took
/// away. One read-and-apply per merge request at a time (its lock; every caller also holds the
/// repo's), so a read is never applied after a newer one.
///
/// Any read that doesn't come back whole, whatever kept it from being (a list that moved under
/// it, a page that couldn't be read, more reviews than roll reads, a host that's down or refuses
/// roll), leaves the merge request's approvals from the host unknown at once: they stop counting
/// (unknown is "not approved"), while the change requests roll last read keep counting (unknown
/// never lifts a block). A `host_verdict` notice says why, and the next whole read takes it away
/// and puts each verdict back. A read that failed for a reason that can pass goes back as an
/// error, to be retried with backoff; one with more reviews than roll reads is done (it would fail
/// the same) and is read again at the merge request's next review event and in reconcile's
/// rotation.
pub(crate) async fn read_verdicts(code: &Code, side: &HostSide, r: &RepoRow, number: u64, hints: &[Hint]) -> Result<()> {
    let lock = code.hosts.lock(&format!("{}#mr{number}", r.id));
    let _one = lock.lock().await;
    let Some(c) = change_for(code, r, number)? else { return Ok(()) };
    let unknown = format!("host-unknown:{}", c.id);
    let e = match side.forge.reviews(&side.remote.repo_path(), number).await {
        Ok(read) => {
            let ours = |d: &ReviewDraft| d.author.as_deref().is_some_and(|a| trust::is_ours(side, a, d.author_id.as_deref()));
            let approved = read.iter().any(|d| ours(d) && d.verdict == code_forge::Verdict::Approve);
            match_read(code, side, r, &c, read, hints).await?;
            // An approval roll's account couldn't take back that's gone now (taken back by hand,
            // or a later try that failed only to answer): nothing is left to say.
            if !approved && crate::github::mark(code, &format!("host-withdraw:{}", c.id))?.is_some() {
                let key = format!("host-verdict:{}", c.id);
                if crate::github::mark(code, &key)?.is_some_and(|h| h.starts_with("approve")) {
                    crate::github::set_mark(code, &key, "none")?;
                }
                note_withdrawal(code, r, &c.id, number, None)?;
            }
            if crate::github::mark(code, &unknown)?.is_some() {
                crate::github::clear_mark(code, &unknown)?;
                code.emit_change(&code.change_or_404(&c.id)?);
            }
            return Ok(());
        }
        Err(ForgeError::Unsupported { .. }) => return Ok(()),
        Err(e) => e,
    };
    let host = side.remote.kind.display();
    let what = match &e {
        ForgeError::TooMany(_) => format!("this merge request has more reviews on {host} than roll reads ({e})"),
        _ => format!("this merge request's reviews on {host} couldn't be read whole ({e})"),
    };
    let source = side.remote.kind.as_str();
    let why = if crate::review::decides(source) {
        format!("{what}: approvals there don't count in roll until they can be read, and the change requests roll read before still do. To land without one, someone who can push dismisses it in roll.")
    } else {
        format!("{what}: what roll shows of them may be out of date (on {host} reviews are shown for information; approve or request changes in roll).")
    };
    for v in code.db.reviews(&c.id)?.into_iter().filter(|v| v.source == source && !v.dismissed && v.verdict == Verdict::Approve) {
        if code.db.dismiss_review(&v.id, "roll", UNKNOWN)?
            && let Some(v) = code.db.review(&v.id)?
        {
            code.emit(&r.id, "review", serde_json::to_value(&v).unwrap_or_default());
        }
    }
    if crate::github::mark(code, &unknown)?.as_deref() != Some(why.as_str()) {
        crate::github::set_mark(code, &unknown, &why)?;
        code.emit_change(&code.change_or_404(&c.id)?);
    }
    match e {
        ForgeError::TooMany(_) => Ok(()),
        e => Err(super::forge_error(e)),
    }
}

/// Why roll set aside a host approval while the host's reviews couldn't be read whole.
const UNKNOWN: &str = "the host's reviews couldn't be read whole";

/// Make roll's verdicts from the host on change `c` equal `read`, one whole read of the host's
/// current state: each verdict in it applied ([`review`]), and every verdict from the host that it
/// doesn't list dismissed (every host's read names each person's verdict by one key per person,
/// so one it doesn't list is gone: a review deleted on the host, which no host sends an event
/// for, stops deciding at the next read).
///
/// The head a verdict is of: the one the host names for that review (Gitea), else the one its
/// event named (`hints`, for its author), else the head of roll's latest record of that person's
/// verdict (a verdict that changed since was given on that head or a later one, so this errs
/// towards stale), else, for a change request, the change's head now. An approval with none of
/// those (first seen by a read, its event lost) is of no head roll knows, and decides nothing
/// until an event names one.
async fn match_read(code: &Code, side: &HostSide, r: &RepoRow, c: &Change, read: Vec<ReviewDraft>, hints: &[Hint]) -> Result<()> {
    let source = side.remote.kind.as_str();
    let git = |cs: &str| code.store.resolve(&r.id, cs).ok().flatten().and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten()).map(|(g, _)| g.hex());
    let mut listed = std::collections::HashSet::new();
    for mut d in read {
        listed.insert(d.id.clone());
        if d.head.is_none() {
            let author = d.author.as_deref().unwrap_or("");
            let hint = hints.iter().find(|h| match (h.author_id.as_deref(), d.author_id.as_deref()) {
                (Some(a), Some(b)) => a == b,
                _ => h.author.eq_ignore_ascii_case(author),
            });
            let verdict = match d.verdict {
                code_forge::Verdict::Approve => Verdict::Approve,
                code_forge::Verdict::RequestChanges => Verdict::RequestChanges,
                code_forge::Verdict::Comment => Verdict::Comment,
            };
            let kept = || code.db.review_by_external(&r.id, source, &d.id).ok().flatten().and_then(|v| git(&v.head));
            d.head = hint.and_then(|h| h.head.clone()).or_else(kept).or_else(|| (verdict == Verdict::RequestChanges).then(|| git(&c.head)).flatten());
            // Asked for again since a person dismissed it in roll: a new request, under a new key
            // (the read alone can't tell it from the dismissed one, which would stand).
            if verdict == Verdict::RequestChanges
                && hint.is_some_and(|h| h.asked_for_changes)
                && let Some(v) = code.db.review_by_external(&r.id, source, &d.id)?
                && v.dismissed
                && v.dismissed_by.as_deref() != Some("roll")
            {
                code.db.set_review_external(&v.id, &format!("{}#{}", d.id, v.id), v.url.as_deref())?;
            }
        }
        review(code, side, r, d).await?;
    }
    for v in code.db.reviews(&c.id)? {
        let unlisted = v.source == source && v.external_id.as_ref().is_some_and(|id| !listed.contains(id) && !id.contains('#'));
        // Already dismissed, and gone from the host now: its key is retired, so that person's
        // next verdict there is a new one, not the dismissed one read again.
        if unlisted && v.dismissed {
            if let Some(id) = &v.external_id {
                code.db.set_review_external(&v.id, &format!("{id}#{}", v.id), v.url.as_deref())?;
            }
            continue;
        }
        let gone = unlisted && !v.dismissed;
        if gone && code.db.dismiss_review(&v.id, "roll", &format!("no longer on {}", side.remote.kind.display()))? {
            if let Some(v) = code.db.review(&v.id)? {
                code.emit(&r.id, "review", serde_json::to_value(&v).unwrap_or_default());
            }
            code.emit_change(&code.change_or_404(&c.id)?);
        }
    }
    Ok(())
}

/// A comment on lines, or a reply in a thread roll keeps: into that thread, running its `@roll`
/// command. `false` when it's neither (a comment in the conversation).
pub(crate) async fn comment(code: &Code, side: &HostSide, r: &RepoRow, cm: &CommentDraft, author: &str) -> Result<bool> {
    let code_forge::Thread::Change(number) = cm.on else { return Ok(false) };
    let source = side.remote.kind.as_str();
    // The thread it's in: by the host's thread id, or (Bitbucket's replies name the comment they
    // answer) by that comment's.
    let known = match cm.thread.as_deref() {
        Some(t) => match code.db.thread_by_external(&r.id, source, t)? {
            Some(th) => Some(th),
            None => match code.db.comment_by_external(&r.id, source, t)? {
                Some(x) => code.db.thread(&x.thread)?,
                None => None,
            },
        },
        None => None,
    };
    if known.is_none() && cm.at.is_none() {
        return Ok(false);
    }
    let Some(c) = change_for(code, r, number)? else { return Ok(true) };
    // A redelivery.
    if code.db.comment_by_external(&r.id, source, &cm.id)?.is_some() {
        return Ok(true);
    }
    let by = Reviewer::user(author);
    let inside = trust::inside(code, side, &r.id, Some(author), cm.author_id.as_deref(), cm.outside).await;
    let th = match (known, &cm.at) {
        (Some(th), _) => code.reply(r, &c, &th, &by, &cm.body, &Origin { source, external_id: Some(&cm.id), outside: !inside, validate: false })?,
        (None, Some(at)) => {
            let key = cm.thread.clone().unwrap_or_else(|| cm.id.clone());
            let th = open_thread(code, r, &c, source, &by, at, &key, &cm.id, &cm.body, !inside)?;
            code.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
            code.emit_change(&code.change_or_404(&c.id)?);
            th
        }
        (None, None) => return Ok(false),
    };
    if code_review::commands::parse(&cm.body).is_some() && trust::first_command(code, &r.id, &cm.id)? {
        let who = super::commands::Who::on_host(side, author, cm.author_id.as_deref());
        super::commands::in_thread(code, r, source, &c.id, &th, &by, &who, &cm.body, std::future::ready(inside)).await?;
    }
    Ok(true)
}

/// A comment edited on the host: the text roll keeps of it, when it's in a thread here.
/// Never one roll posted, whoever edited it there (an admin who removes roll's mark doesn't change
/// what roll said).
pub(crate) fn edited(code: &Code, side: &HostSide, r: &RepoRow, cm: &CommentDraft) -> Result<()> {
    if let Some(x) = code.db.comment_by_external(&r.id, side.remote.kind.as_str(), &cm.id)?.filter(|x| x.source != "roll") {
        code.db.edit_comment(&x.id, &cm.body)?;
        emit_thread(code, r, &x.thread)?;
    }
    Ok(())
}

/// A thread for a host's comment on lines, keyed by the host's thread id (`key`).
#[allow(clippy::too_many_arguments)]
fn open_thread(code: &Code, r: &RepoRow, c: &Change, source: &str, by: &Reviewer, at: &Position, key: &str, comment: &str, body: &str, outside: bool) -> Result<Thread> {
    let id = new_id("th");
    let line = at.line.max(1);
    code.db.insert_thread(&crate::review::store::NewThread {
        id: &id,
        change_id: &c.id,
        repo_id: &r.id,
        review_id: None,
        path: &at.path,
        side: if at.side == Side::Old { "old" } else { "new" },
        line,
        start_line: at.start_line.clamp(1, line),
        revision: c.revision,
        at: &c.head,
        source,
        external_id: Some(key),
    })?;
    code.db.insert_comment(&new_id("cm"), &id, &r.id, by, body, source, Some(comment), outside, None)?;
    code.db.thread(&id)?.ok_or_else(|| Error::NotFound(format!("thread {id}")))
}

/// A thread resolved or reopened on the host, by someone who can push; the state the host has is
/// kept (`host-resolved:`), so it isn't sent back.
pub(crate) async fn resolved(code: &Code, side: &HostSide, r: &RepoRow, thread: &str, resolved: bool, by: Option<&str>) -> Result<()> {
    if by.is_some_and(|b| trust::is_ours(side, b, None)) {
        return Ok(());
    }
    let source = side.remote.kind.as_str();
    let Some(th) = code.db.thread_by_external(&r.id, source, thread)? else { return Ok(()) };
    if !trust::inside(code, side, &r.id, by, None, true).await {
        return Ok(());
    }
    let who = by.map(|b| format!("@{b}")).unwrap_or_else(|| source.to_string());
    code.db.write(|c| {
        crate::github::set_mark_in(c, &format!("host-resolved:{}", th.id), if resolved { "1" } else { "0" })?;
        crate::db::Db::thread_resolved_in(c, &th.id, resolved.then_some(who.as_str()))
    })?;
    emit_thread(code, r, &th.id)?;
    if let Ok(c) = code.change_or_404(&th.change) {
        code.emit_change(&c);
    }
    Ok(())
}

// ── out ──

fn wrap(e: Error) -> Failure {
    Failure::transient(e.to_string())
}

fn done(code: &Code, key: &str) -> Result<bool, Failure> {
    Ok(crate::github::mark(code, key).map_err(wrap)?.is_some_and(|v| v != "pending"))
}

fn set_done(code: &Code, key: &str, value: &str) -> Result<(), Failure> {
    crate::github::set_mark(code, key, value).map_err(wrap)
}

/// The change's merge request number and the git commit of its head.
fn number_and_head(code: &Code, r: &RepoRow, c: &Change) -> Option<(u64, String)> {
    let number = c.github_pr?;
    let cs = code.store.resolve(&r.id, &c.head).ok().flatten()?;
    let (commit, _) = code.store.derive_git(&r.id, &cs).ok()?;
    Some((number, commit.hex()))
}

fn position(th: &Thread) -> Position {
    Position { path: th.path.clone(), side: if th.side == "old" { Side::Old } else { Side::New }, line: th.line, start_line: th.start_line }
}

/// A host that can't take a thread on these lines (its diff doesn't have them, or it has no line
/// comments): the comment goes in the conversation, naming its file and line.
fn flat(th: &Thread, body: &Body) -> Body {
    let side = if th.side == "old" { " (before)" } else { "" };
    // A pushed path can hold anything: a value on roll's line, no backticks.
    let path: String = th.path.chars().map(|c| if c == '`' { '?' } else { c }).collect();
    // Line 0: on the whole file.
    let at = if th.line == 0 { "the file".to_string() } else { format!("line {}", th.line) };
    Body::new().roll("**`").inline(path).roll(format!("`, {at}{side}**\n\n")).and(body.clone())
}

/// A refusal that means "not on these lines here", not "try again".
fn not_here(e: &ForgeError) -> bool {
    matches!(e, ForgeError::Refused { status: 400 | 404 | 409 | 422, .. } | ForgeError::Unsupported { .. } | ForgeError::Invalid(_))
}

/// roll's first comment of a thread: a thread on the host's lines, or the conversation when it
/// can't be there.
async fn start(code: &Code, side: &HostSide, number: u64, head: &str, th: &Thread, first: &crate::review::Comment) -> Result<(), Failure> {
    let body = crate::github::reviews::signed(&first.author, &first.body);
    // On the whole file: the conversation (the hosts' file comments differ, and some have none).
    let placed = if th.line == 0 {
        Err(ForgeError::Unsupported { what: "comments on a whole file", host: side.remote.kind })
    } else {
        side.forge.start_thread(&side.remote.repo_path(), number, head, &position(th), &body).await
    };
    match placed {
        Ok(id) => {
            code.db.set_thread_external(&th.id, &id).map_err(|e| wrap(e.into()))?;
            code.db.set_comment_external(&first.id, &id).map_err(|e| wrap(e.into()))?;
        }
        Err(e) if not_here(&e) => {
            say(side, code_forge::Thread::Change(number), &flat(th, &body)).await?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// A review made in roll, posted once: its threads, its text, and the verdict as roll's account
/// (never for a review from outside the repo).
pub(crate) async fn post_review(code: &Code, side: &HostSide, r: &RepoRow, id: &str) -> Result<(), Failure> {
    let Some(v) = code.db.review(id).map_err(|e| wrap(e.into()))? else { return Ok(()) };
    if v.source != "roll" || v.external_id.is_some() || v.dismissed {
        return Ok(());
    }
    let key = format!("host-review:{id}");
    if done(code, &key)? {
        return Ok(());
    }
    let c = code.change_or_404(&v.change).map_err(wrap)?;
    let Some((number, head)) = number_and_head(code, r, &c) else { return Ok(()) };
    let threads: Vec<Thread> =
        code.db.threads(&c.id).map_err(|e| wrap(e.into()))?.into_iter().filter(|t| t.review.as_deref() == Some(id) && t.external_id.is_none() && !t.outdated).collect();
    for th in &threads {
        let Some(first) = th.comments.first() else { continue };
        let k = format!("host-comment:{}", first.id);
        if !done(code, &k)? {
            start(code, side, number, &head, th, first).await?;
            set_done(code, &k, "done")?;
        }
    }
    let body = crate::github::reviews::signed(&v.reviewer, &v.body);
    let decided = matches!(v.verdict, Verdict::Approve | Verdict::RequestChanges);
    let kept = sync_verdict(code, side, r, &c.id).await? == Some(v.id.clone());
    let said_key = format!("{key}:said");
    if !kept && !done(code, &said_key)? && (decided || !v.body.trim().is_empty()) {
        let lead = match v.verdict {
            Verdict::Approve => "**Approved** in roll\n\n",
            Verdict::RequestChanges => "**Changes requested** in roll\n\n",
            Verdict::Comment => "",
        };
        let made = say(side, code_forge::Thread::Change(number), &Body::new().roll(lead).and(body)).await?;
        code.db.set_review_external(&v.id, &made, None).map_err(|e| wrap(e.into()))?;
        set_done(code, &said_key, "done")?;
    }
    set_done(code, &key, "done")
}

/// roll's own verdict on a merge request, kept in line with roll's reviews of its change. roll's
/// account approves only the head a roll review approved, and only while that head is the
/// change's: the newest deciding review from inside the repo, not dismissed, approving the current
/// head (or requesting changes, whichever head). Anything else takes back what roll's account
/// approved (GitLab unapproves, Gitea dismisses roll's own review, Bitbucket and Azure withdraw).
/// `host-verdict:<change>` holds what the host has, by head (`approve@<sha>`), so an approval the
/// host cleared on a push goes back up only once roll approved the new head; `…:given` the ids of
/// the reviews roll's account made for its verdicts that haven't been taken back (Gitea's), which
/// a withdrawal takes back by id, never by finding them in the host's list. A withdrawal that
/// fails is never recorded as done: it's retried from the queue, and until it's done the change
/// and the repo's remote say so. The review whose text the host kept with the verdict (Gitea's).
pub(crate) async fn sync_verdict(code: &Code, side: &HostSide, r: &RepoRow, change: &str) -> Result<Option<String>, Failure> {
    let c = code.change_or_404(change).map_err(wrap)?;
    let Some((number, head)) = number_and_head(code, r, &c) else { return Ok(None) };
    let reviews = code.db.reviews(&c.id).map_err(|e| wrap(e.into()))?;
    let deciding = reviews.iter().filter(|v| v.source == "roll" && !v.dismissed && !v.outside && matches!(v.verdict, Verdict::Approve | Verdict::RequestChanges)).max_by_key(|v| v.seq);
    let (want, by) = match deciding {
        Some(v) if v.verdict == Verdict::Approve && v.head == c.head => (format!("approve@{head}"), Some(v)),
        Some(v) if v.verdict == Verdict::RequestChanges => ("request_changes".to_string(), Some(v)),
        _ => ("none".to_string(), None),
    };
    let key = format!("host-verdict:{}", c.id);
    let have = crate::github::mark(code, &key).map_err(wrap)?;
    let kept_key = format!("{key}:kept");
    if have.as_deref().unwrap_or("none") == want {
        return crate::github::mark(code, &kept_key).map_err(wrap);
    }
    // Nothing roll's account approved to take back, and nothing to give: done.
    if want == "none" && have.is_none() {
        return Ok(None);
    }
    let to = match by.map(|v| v.verdict) {
        Some(Verdict::Approve) => code_forge::Verdict::Approve,
        Some(Verdict::RequestChanges) => code_forge::Verdict::RequestChanges,
        _ => code_forge::Verdict::Comment,
    };
    // Taking back an approval roll's account gave (to nothing, or to a request for changes).
    let withdrawing = have.as_deref().is_some_and(|h| h.starts_with("approve")) && to != code_forge::Verdict::Approve;
    let body = by.map(|v| crate::github::reviews::signed(&v.reviewer, &v.body)).unwrap_or_default();
    // The reviews roll's account was given, with the repository (by the host's id) and merge
    // request they're on: ids kept for another one (the change points elsewhere now) take back
    // nothing here, and nothing of roll's stands here to take back.
    let given_key = format!("{key}:given");
    let here = Given { repo: side.remote.id.clone().unwrap_or_else(|| side.remote.path.clone()), number, ids: Vec::new() };
    let kept_given: Option<Given> = crate::github::mark(code, &given_key).map_err(wrap)?.and_then(|v| serde_json::from_str(&v).ok());
    let mut given = match kept_given {
        Some(g) if g.repo == here.repo && g.number == number => g,
        Some(_) if to == code_forge::Verdict::Comment => {
            crate::github::clear_mark(code, &given_key).map_err(wrap)?;
            note_withdrawal(code, r, &c.id, number, None).map_err(wrap)?;
            crate::github::clear_mark(code, &kept_key).map_err(wrap)?;
            set_done(code, &key, &want)?;
            return Ok(None);
        }
        _ => here,
    };
    let mut kept = None;
    match side.forge.set_verdict(&side.remote.repo_path(), number, &head, to, &body, &given.ids).await {
        Ok(placed) => {
            if placed.kept_body {
                kept = by.map(|v| v.id.clone());
            }
            // Taken back: none stands. Given: one more to take back, kept before anything else.
            match (to, placed.review) {
                (code_forge::Verdict::Comment, _) => given.ids.clear(),
                (_, Some(id)) => given.ids.push(id),
                _ => {}
            }
            match given.ids.is_empty() {
                true => crate::github::clear_mark(code, &given_key).map_err(wrap)?,
                false => set_done(code, &given_key, &serde_json::to_string(&given).unwrap_or_default())?,
            }
        }
        Err(e) if withdrawing => {
            let why = format!("roll's approval on {} could not be withdrawn: {e}", side.remote.kind.display());
            note_withdrawal(code, r, &c.id, number, Some(&why)).map_err(wrap)?;
            return Err(e.into());
        }
        // The host won't take an approval or a request for changes from roll's account (its own
        // merge request): the review's text says it.
        Err(e) if not_here(&e) || matches!(e, ForgeError::Unauthorized | ForgeError::Refused { .. }) => {
            tracing::info!(change = %c.id, error = %e, "the host took no verdict from roll's account; said in a comment");
        }
        Err(e) => return Err(e.into()),
    }
    if withdrawing || have.is_some() {
        note_withdrawal(code, r, &c.id, number, None).map_err(wrap)?;
    }
    match &kept {
        Some(id) => set_done(code, &kept_key, id)?,
        None => crate::github::clear_mark(code, &kept_key).map_err(wrap)?,
    }
    set_done(code, &key, &want)?;
    Ok(kept)
}

/// The reviews roll's account made for its verdicts on one merge request that haven't been taken
/// back (`host-verdict:<change>:given`): Gitea takes them back by these ids.
#[derive(serde::Serialize, serde::Deserialize)]
struct Given {
    /// The repository, by the host's id for it (its path where it has none).
    repo: String,
    number: u64,
    ids: Vec<String>,
}

/// `why` roll's approval on the host couldn't be taken back from change `change` (merge request
/// `number`), on the change (a `host_verdict` notice) and on the repo's remote; `None` once it was.
fn note_withdrawal(code: &Code, r: &RepoRow, change: &str, number: u64, why: Option<&str>) -> Result<()> {
    let key = format!("host-withdraw:{change}");
    match why {
        Some(w) => crate::github::set_mark(code, &key, w)?,
        None => crate::github::clear_mark(code, &key)?,
    }
    let prefix = format!("#{number}: ");
    super::update_remote(code, &r.id, |rm| {
        rm.notes.retain(|n| !n.starts_with(&prefix));
        if let Some(w) = why {
            rm.notes.push(format!("{prefix}{w}"));
            let over = rm.notes.len().saturating_sub(20);
            rm.notes.drain(..over);
        }
    })?;
    if let Ok(c) = code.change_or_404(change) {
        code.emit_change(&c);
    }
    Ok(())
}

/// The marks (`<kind>:<change>`) a merge request's change says on its page.
pub(crate) const NOTED: [&str; 2] = ["host-withdraw", "host-unknown"];

/// What a change on a host should know about its verdicts there: an approval roll's account
/// couldn't take back, verdicts the host's reviews couldn't be read whole for, and, where the
/// host's reviews are only shown (Bitbucket Data Center), that they don't decide.
pub(crate) fn notices(code: &Code, c: &Change, reads: &Reads) -> Vec<crate::model::Blocker> {
    let Some(origin) = &c.origin else { return Vec::new() };
    let mut out: Vec<crate::model::Blocker> = NOTED
        .into_iter()
        .filter_map(|k| reads.mark(code, &format!("{k}:{}", c.id)).ok().flatten())
        .map(|why| crate::model::Blocker::new("host_verdict", why))
        .collect();
    let source = origin.host.as_str();
    if !crate::review::decides(source)
        && reads.reviews(code, c).is_ok_and(|all| all.iter().any(|v| v.source == source && !v.dismissed && matches!(v.verdict, Verdict::Approve | Verdict::RequestChanges)))
    {
        let host = origin.host.display();
        out.push(crate::model::Blocker::new(
            "host_verdict",
            format!("Reviews on {host} are shown for information and don't decide here: approve or request changes in roll."),
        ));
    }
    out
}

/// Comments made in roll in a thread on a merge request's change: a new thread starts one on the
/// host, a reply answers in it; then its resolution.
pub(crate) async fn post_thread(code: &Code, side: &HostSide, r: &RepoRow, id: &str) -> Result<(), Failure> {
    let Some(th) = code.db.thread(id).map_err(|e| wrap(e.into()))? else { return Ok(()) };
    let c = code.change_or_404(&th.change).map_err(wrap)?;
    let Some((number, head)) = number_and_head(code, r, &c) else { return Ok(()) };
    // A thread opened as part of a roll review goes with the review.
    if th.external_id.is_none() && th.review.is_some() {
        return Ok(());
    }
    for cm in th.comments.iter().filter(|cm| cm.source == "roll" && cm.external_id.is_none()) {
        let k = format!("host-comment:{}", cm.id);
        if done(code, &k)? {
            continue;
        }
        let current = code.db.thread(&th.id).map_err(|e| wrap(e.into()))?.unwrap_or_else(|| th.clone());
        match &current.external_id {
            Some(root) => {
                let body = crate::github::reviews::signed(&cm.author, &cm.body);
                            match side.forge.reply(&side.remote.repo_path(), number, root, &body).await {
                    Ok(made) => code.db.set_comment_external(&cm.id, &made).map_err(|e| wrap(e.into()))?,
                    Err(e) if not_here(&e) => {
                        say(side, code_forge::Thread::Change(number), &flat(&current, &body)).await?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            None if current.outdated => {}
            None => start(code, side, number, &head, &current, cm).await?,
        }
        set_done(code, &k, "done")?;
    }
    sync_resolution(code, side, number, &th.id).await
}

/// A thread resolved or reopened in roll: the same on the host, where it can. The state the host
/// has is kept (`host-resolved:<thread>`), so nothing is sent twice or echoed back.
async fn sync_resolution(code: &Code, side: &HostSide, number: u64, thread: &str) -> Result<(), Failure> {
    let Some(th) = code.db.thread(thread).map_err(|e| wrap(e.into()))? else { return Ok(()) };
    let Some(root) = th.external_id.clone() else { return Ok(()) };
    let key = format!("host-resolved:{}", th.id);
    let found = code
        .db
        .sql()
        .query_row(
            "SELECT resolved_at IS NOT NULL, (SELECT value FROM github_marks WHERE key = ?) FROM review_threads WHERE id = ?",
            params![key, th.id],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(|e| wrap(e.into()))?;
    let Some((resolved, have)) = found else { return Ok(()) };
    let want = if resolved { "1" } else { "0" };
    match have.as_deref() {
        Some(have) if have == want => return Ok(()),
        // Never resolved anywhere: threads start open.
        None if !resolved => return Ok(()),
        _ => {}
    }
    match side.forge.resolve_thread(&side.remote.repo_path(), number, &root, resolved).await {
        Ok(()) => {}
        // Gitea and Forgejo have no API for it: the thread stays as people leave it there.
        Err(ForgeError::Unsupported { .. }) => {}
        Err(e) => return Err(e.into()),
    }
    set_done(code, &key, want)
}
