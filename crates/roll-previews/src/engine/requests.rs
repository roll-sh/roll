//! What the API asks of previews: create, delete, refresh, reset, sleep, wake, logs.

use super::*;

/// How long a preview's metrics are kept before they're read again (ms).
const METRICS_FOR: i64 = 10_000;
/// How long a preview's errors are kept before they're read again (ms).
pub(super) const ERRORS_FOR: i64 = 10_000;

/// The span of minutes a preview's errors are read over: 5–1,440, rounded up to a 15-minute step
/// (the dashboard's 60, 360 and 1,440 stay as they are), so asking for every minute in between
/// can't step past [`ERRORS_FOR`]'s cache.
pub fn error_span(minutes: i64) -> i64 {
    (minutes.clamp(5, 1440) + 14) / 15 * 15
}

/// The least time between two rebuilds by one deploy hook (ms).
pub const HOOK_EVERY: i64 = 60_000;

/// How often the leader reads every unresolved note's work item, whatever roll code said changed
/// ([`Engine::tend_fixed_notes`]).
pub const FIXED_NOTES_SWEPT_EVERY: std::time::Duration = std::time::Duration::from_secs(180);
/// Why a fork's preview takes no picture of a reviewer's own screen: the capture runs in the
/// page, so its code could ask for the whole monitor and keep the frames, or send a picture of
/// its own as the reviewer's.
const OWN_SCREEN_FORK: &str = "a fork's preview takes no picture of your own screen: its page's code would be taking it";

/// Whether `author` (a change's, or who made a preview) is one of `names` (a person's handle and
/// linked GitHub logins), as a change's author may be written `@handle` and in any case.
fn named(names: &[&str], author: &str) -> bool {
    let author = author.trim_start_matches('@');
    !author.is_empty() && names.iter().any(|n| n.eq_ignore_ascii_case(author))
}

/// `text` with each of `words` (a preview's own names) as `*`.
/// A URL's origin as a browser serializes it (`https://host[:port]`, no default port).
/// What [`Engine::kept_assets`] read of one picture or font: its type and bytes to keep, a photo
/// past 1 MiB to read again and shrink (its URL), one to shrink (then waiting on the sandbox), why
/// roll didn't keep it, or nothing to say.
enum ToKeep {
    Asset(&'static str, Vec<u8>),
    Big(String),
    /// A photo to shrink, and its source's key ([`Engine::came_to`]).
    Shrink(crate::recording::assets::Shrink, String),
    Shrinking,
    Skip(String),
    None,
}

/// What a replay's source came to in a preview ([`Engine::came_to`]).
#[derive(Clone)]
pub(super) enum CameTo {
    /// The digest of what was kept of it.
    Kept(String),
    /// Why nothing was, said of its bytes (not a font, the sandbox's own verdict on the photo):
    /// the same every time, so asked once a preview.
    Verdict(String),
    /// Why nothing was this time (a timeout, the network, a site's error, a sandbox that broke):
    /// asked again once [`FAILED_FOR`] has passed since `at`.
    Failed(String, std::time::Instant),
}

/// What a source came to, for [`Engine::comes_to`].
enum Made<'a> {
    Bytes(&'a [u8]),
    Verdict(String),
    Failed(String),
}

/// A node's slots for one kind of work (shrinking photos, fetching other sites' fonts): `node` at
/// once, at most `per` of them one project's, each waited on at most [`SLOT_WAIT`] in all.
pub(super) struct Fair {
    node: Arc<tokio::sync::Semaphore>,
    per: usize,
    projects: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
}

/// One of a [`Fair`]'s slots, held until dropped (it can move to the thread doing the work).
pub(super) struct FairSlot {
    _project: tokio::sync::OwnedSemaphorePermit,
    _node: tokio::sync::OwnedSemaphorePermit,
}

/// Why no [`FairSlot`] was taken.
#[derive(Debug, PartialEq)]
pub(super) enum NoSlot {
    /// None came within the wait.
    Waited,
    /// The node is shutting down.
    Closed,
}

impl Fair {
    pub(super) fn new(node: usize, per: usize) -> Fair {
        Fair { node: Arc::new(tokio::sync::Semaphore::new(node)), per, projects: Mutex::new(HashMap::new()) }
    }

    /// A slot for `project`: its own first (at most `per`), then the node's, within `wait`.
    pub(super) async fn take(&self, project: &str, wait: std::time::Duration) -> std::result::Result<FairSlot, NoSlot> {
        let mine = {
            let mut m = self.projects.lock();
            // A project's semaphore lives while anything holds or waits on it.
            m.retain(|_, s| Arc::strong_count(s) > 1);
            m.entry(project.to_string()).or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(self.per))).clone()
        };
        let take = async {
            let p = mine.acquire_owned().await.map_err(|_| NoSlot::Closed)?;
            let n = self.node.clone().acquire_owned().await.map_err(|_| NoSlot::Closed)?;
            Ok(FairSlot { _project: p, _node: n })
        };
        tokio::time::timeout(wait, take).await.unwrap_or(Err(NoSlot::Waited))
    }
}

/// How long another site's font is waited on (rolld's guarded client gives up at 15 s itself).
const OUTSIDE_FOR: std::time::Duration = std::time::Duration::from_secs(20);
/// The most replays' photos a node shrinks at once (each a sandbox of 1 GiB, up to 80 s), and
/// the most other sites' fonts it fetches at once (each a blocking thread for up to 15 s).
pub(super) const SHRINKS_AT_ONCE: usize = 2;
pub(super) const OUTSIDE_AT_ONCE: usize = 4;
/// Of those, the most one project holds at once: one shrink, two fonts' fetches.
pub(super) const SHRINKS_A_PROJECT: usize = 1;
pub(super) const OUTSIDE_A_PROJECT: usize = 2;
/// How long a recording waits for one of those slots before it keeps the photo or font out,
/// saying so.
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// How long a source that failed for a reason not its own ([`CameTo::Failed`]) stays failed.
const FAILED_FOR: std::time::Duration = std::time::Duration::from_secs(600);
/// The most sources [`Engine::came_to`] remembers on a node; past it, it starts again.
const KEPT_FROM_MAX: usize = 4096;

/// `n` bytes in MiB, as a reason says them.
fn mib(n: usize) -> String {
    format!("{:.1} MiB", n as f64 / f64::from(1 << 20))
}

fn url_origin(url: &str) -> Option<String> {
    url::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.origin().ascii_serialization())
}

pub fn without_words(text: &str, words: &[String]) -> String {
    words.iter().fold(text.to_string(), |t, w| t.replace(w.as_str(), "*"))
}

/// A note's session replay as it's read ([`Engine::note_recording`]).
pub struct NoteRecording {
    /// The cleaned recording (`recording::clean`'s JSON).
    pub json: String,
    /// Where its page was served from: the only origin its player loads anything from.
    pub origin: String,
    /// A share link's guest's.
    pub guest: bool,
}

/// Which of a project's open notes `GET /v1/previews/projects/{project}/notes` keeps.
#[derive(Clone, Debug, Default)]
pub struct NotesFilter {
    /// Only those nobody but their author has said anything under.
    pub unanswered: bool,
    /// Only those assigned to this roll handle (`Some(None)`: to nobody).
    pub assignee: Option<Option<String>>,
    pub priority: Option<crate::notes::Priority>,
}

/// Whom a note or a reply mails, besides its words ([`Engine::tell`]).
struct Told<'a> {
    /// A new note's person: the change's author, or [`Engine::branch_person`].
    author: Option<&'a str>,
    /// A reply's note's author, and its thread when it was read.
    note_author: Option<&'a str>,
    thread: Option<&'a crate::notes::Note>,
    /// Whom it mentions ([`Engine::mentions`]).
    mentions: &'a [String],
    /// A share link's guest's words: a reply tells the note's author and nobody else.
    outside: bool,
}

impl Engine {
    // ── what the API asks for ──

    /// The feedback left on `path` of a preview's pages (the latest 50, oldest first), for the
    /// button that lists it: roll previews' own proxy, and roll apps' for its `pv-` environments.
    /// Nothing for a preview that doesn't exist.
    pub async fn notes_of(&self, preview: &str, path: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        let mut here: Vec<crate::notes::Note> = self.open_notes(preview).await?.into_iter().filter(|n| n.path == path).collect();
        let skip = here.len().saturating_sub(50);
        here.drain(..skip);
        Ok(here)
    }

    /// The notes left on a preview's pages that nobody has resolved, every page's (the latest
    /// 500, oldest first): `GET …/notes`, and the page's button by path.
    pub async fn open_notes(&self, preview: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        let Ok(row) = self.store.row(preview) else { return Ok(Vec::new()) };
        let mut here = self.open_notes_in([&row]).await?.remove(preview).unwrap_or_default();
        let cropped = self.store.cropped_notes(preview)?;
        let work = self.store.note_work(preview)?;
        for n in &mut here {
            n.work = work.get(&n.id).map(|(number, url)| crate::notes::NoteWork { number: *number, url: url.clone() });
            let (seen, own) = cropped.get(&n.id).cloned().unzip();
            n.crop = seen.is_some();
            n.crop_as = seen.flatten();
            n.crop_own = own.flatten().is_some();
        }
        Ok(here)
    }

    /// Which notes are open on each of `rows`' previews, by preview (one with none is left out):
    /// the notes nobody has resolved, the latest 500, oldest first. A change's preview's are its
    /// change's comment reviews; one of no change (a branch's, main's, a Git URL service's) keeps
    /// its own ([`Store::add_own_note`]). Read for all of them at once, however many: one batched
    /// read of their changes' notes ([`Source::feedback_of`]), one of the previews' own and one
    /// of what's resolved, so a list counts its rows' notes without a read per row.
    ///
    /// [`Source::feedback_of`]: crate::ports::Source::feedback_of
    /// [`Store::add_own_note`]: crate::store::Store::add_own_note
    pub async fn open_notes_in<'a>(&self, rows: impl IntoIterator<Item = &'a crate::store::Row>) -> anyhow::Result<std::collections::HashMap<String, Vec<crate::notes::Note>>> {
        let rows: Vec<&crate::store::Row> = rows.into_iter().collect();
        if rows.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let changes: Vec<String> = rows.iter().filter_map(|r| r.change_id.clone()).collect();
        let mut feedback = if changes.is_empty() { Default::default() } else { self.source.feedback_of(&changes).await? };
        let own: Vec<String> = rows.iter().filter(|r| r.change_id.is_none()).map(|r| r.id.clone()).collect();
        let mut kept = if own.is_empty() { Default::default() } else { self.store.own_notes_of(&own)? };
        let resolved = self.store.resolved_notes_of(&rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>())?;
        let mut open = std::collections::HashMap::new();
        for r in rows {
            let id = r.id.as_str();
            let all = match r.change_id.as_deref() {
                Some(change) => feedback.remove(change).unwrap_or_default(),
                None => crate::notes::thread(kept.remove(id).unwrap_or_default()),
            };
            let mut here: Vec<crate::notes::Note> = all.into_iter().filter(|n| !resolved.contains(&(id.to_string(), n.id.clone()))).collect();
            let skip = here.len().saturating_sub(500);
            here.drain(..skip);
            if !here.is_empty() {
                open.insert(id.to_string(), here);
            }
        }
        Ok(open)
    }

    /// The open notes across `rows` (a project's previews the caller reads), newest first, each
    /// naming its preview and what it previews (a change, or a branch): `GET /v1/previews/projects/{project}/notes`. `unanswered`:
    /// only those nobody but their author has said anything under. One page of at most `limit`,
    /// from after the cursor `after` ([`crate::notes::cursor`]), and where the next starts
    /// (`None`: that was the last). Read as [`Engine::open_notes_in`] reads them, plus two reads
    /// for the page's work items and pictures.
    ///
    /// A fork's preview's notes are outside text whoever left them (its page's code chose the
    /// path and the element's selector, and its title is its author's), as a guest's are
    /// anywhere: marked `outside`, replies too, so roll MCP's lockdown withholds them and the
    /// dashboard says so.
    pub async fn project_notes(&self, rows: &[crate::store::Row], only: &NotesFilter, after: Option<(i64, String)>, limit: usize) -> anyhow::Result<(Vec<crate::notes::ProjectNote>, Option<String>)> {
        // One being deleted has none: its pages are going.
        let live = || rows.iter().filter(|r| r.desired != crate::Desired::Deleted);
        let mut open = self.open_notes_in(live()).await?;
        // Whom each is assigned to and its priority, read for them all before the page is cut:
        // both are filters.
        let assigned = self.assignments(live()).await?;
        let mut all: Vec<crate::notes::ProjectNote> = Vec::new();
        for r in live() {
            for mut note in open.remove(&r.id).unwrap_or_default() {
                let waits = note.unanswered();
                if only.unanswered && !waits {
                    continue;
                }
                if let Some((assignee, priority)) = assigned.get(&(r.id.clone(), note.id.clone())) {
                    (note.assignee, note.priority) = (assignee.clone(), *priority);
                }
                let theirs = |who: &Option<String>| match who {
                    None => note.assignee.is_none(),
                    Some(handle) => note.assignee.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(handle)),
                };
                if only.assignee.as_ref().is_some_and(|who| !theirs(who)) || only.priority.is_some_and(|p| note.priority != Some(p)) {
                    continue;
                }
                if !r.trusted {
                    note.outside = true;
                    for reply in &mut note.replies {
                        reply.outside = true;
                    }
                }
                all.push(crate::notes::ProjectNote { note, unanswered: waits, preview: r.id.clone(), title: r.title.clone(), change: r.change_id.clone(), branch: r.branch.clone(), repo: r.repo.clone(), number: r.number, github_pr: r.github_pr });
            }
        }
        // Newest first; two at one time (a review's is kept to the second) by id, so a cursor
        // names one place.
        all.sort_by(|a, b| (b.note.at, &b.note.id).cmp(&(a.note.at, &a.note.id)));
        if let Some((at, id)) = &after {
            all.retain(|n| (n.note.at, &n.note.id) < (*at, id));
        }
        let more = all.len() > limit;
        all.truncate(limit);
        let next = more.then(|| all.last().map(|n| crate::notes::cursor(n.note.at, &n.note.id))).flatten();
        let (work, cropped) = self.store.note_extras_of(&all.iter().map(|n| n.preview.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>())?;
        for n in &mut all {
            let key = (n.preview.clone(), n.note.id.clone());
            n.note.work = work.get(&key).map(|(number, url)| crate::notes::NoteWork { number: *number, url: url.clone() });
            let (seen, own) = cropped.get(&key).cloned().unzip();
            n.note.crop = seen.is_some();
            n.note.crop_as = seen.flatten();
            n.note.crop_own = own.flatten().is_some();
        }
        Ok((all, next))
    }

    /// Every note on a preview's pages, resolved ones too, each with its replies: its change's
    /// comment reviews, or the preview's own when it previews no change (a branch's, main's, a
    /// Git URL service's).
    pub(crate) async fn notes_on(&self, r: &Row) -> Result<Vec<crate::notes::Note>> {
        match r.change_id.as_deref() {
            Some(change) => self.source.feedback(change).await.map_err(|e| Error::Internal(format!("{e:#}"))),
            None => Ok(crate::notes::thread(self.store.own_notes_of(std::slice::from_ref(&r.id))?.remove(&r.id).unwrap_or_default())),
        }
    }

    /// `body` (a note or a reply, in a comment review's shape) said on a preview by `by`: a review
    /// on its change, or kept as the preview's own when it previews none, with its `note` event,
    /// and its mail queued as roll code's review would queue it ([`Engine::tell`]): a new note to
    /// the branch's last pusher (or the preview's maker), a reply to its thread, a resolve to the
    /// note's author, and either to whom it mentions. Its id; `None` when the change takes none.
    /// `outside`: a share link's guest's words.
    async fn say_on(&self, r: &Row, body: &str, by: &str, outside: bool) -> anyhow::Result<Option<String>> {
        let Some(change) = r.change_id.as_deref() else {
            let note = match crate::notes::parse_reply(body) {
                Some((to, _)) => self.notes_on(r).await?.into_iter().find(|n| n.id == to),
                None => None,
            };
            let event = crate::notes::NoteEvent::of(r, body, by, outside, note.as_ref().map(|n| n.path.as_str()));
            let mut event = event.ok_or_else(|| Error::BadRequest("expected a note or a reply".into()))?;
            event.mentions = self.mentions(r, body, by, outside).await;
            let review = self.store.add_own_note(&r.id, body, by, outside, &event)?;
            let person = self.branch_person(r);
            let told = Told { author: person.as_deref(), note_author: note.as_ref().map(|n| n.by.as_str()), thread: note.as_ref(), mentions: &event.mentions, outside };
            if let Err(e) = self.tell(r, &review, by, body, &told) {
                tracing::warn!(preview = %r.id, error = %e, "previews: queueing the mail about a note");
            }
            return Ok(Some(review));
        };
        self.source.comment(change, body, by, outside).await
    }

    /// `POST …/{id}/notes`: a note (`body` in the dashboard's shape, `feedbackBody`) or a reply to
    /// one of its notes (`replyBody`), posted by `by` from roll's window, on a preview of no
    /// change: kept as the preview's own. A change's preview's go on its change as reviews (roll
    /// code's own route), so they're a 409 here. Its id.
    pub async fn post_note(&self, id: &str, body: &str, by: &str) -> Result<String> {
        let r = self.store.row(id)?;
        if r.change_id.is_some() {
            return Err(Error::Conflict("a change's preview keeps its notes on the change: post them there as comment reviews".into()));
        }
        if body.len() > crate::notes::DRAFT_MAX {
            return Err(Error::BadRequest(format!("a note is {} KiB at most", crate::notes::DRAFT_MAX >> 10)));
        }
        if let Some((to, _)) = crate::notes::parse_reply(body) {
            if !self.notes_on(&r).await?.iter().any(|n| n.id == to) {
                return Err(Error::NotFound(format!("no note {to} on this preview")));
            }
        } else if crate::notes::parse(body).is_none() {
            return Err(Error::BadRequest("expected a note (\"**Feedback on the preview** · …\") or a reply (\"**Reply on the preview** · `<note>`\")".into()));
        }
        let review = self.say_on(&r, body, by, false).await.map_err(|e| match e.downcast::<Error>() {
            Ok(e) => e,
            Err(e) => Error::Internal(format!("{e:#}")),
        })?;
        let review = review.ok_or_else(|| Error::Internal("the note wasn't kept".into()))?;
        self.store.log(id, &format!("{by} left a note on its page"))?;
        Ok(review)
    }

    /// `by` resolves a note on a preview's page (Vercel Comments): it must be one of the
    /// preview's notes; the page's button stops listing it.
    pub async fn resolve_note(&self, id: &str, note: &str, by: &str) -> Result<()> {
        let r = self.store.row(id)?;
        let notes = self.notes_on(&r).await?;
        if !notes.iter().any(|n| n.id == note) {
            return Err(Error::NotFound(format!("no note {note} on this preview")));
        }
        self.store.resolve_note(id, note, by)?;
        self.store.log(id, &format!("{by} resolved a note on its page"))?;
        // Said under the note too (on a change: its pull request and the note's Slack thread
        // hear it). Best effort: the page has it resolved either way.
        let said = code_control::review::preview_note::reply_body(note, crate::notes::RESOLVED);
        if let Err(e) = self.say_on(&r, &said, by, false).await {
            tracing::warn!(preview = %id, error = %e, "previews: saying a note was resolved");
        }
        self.notes_moved(r).await;
        Ok(())
    }

    /// Whom each of `rows`' notes is assigned to and its priority, as they read now, by
    /// `(preview, note)` (docs/previews.md, "Notes assigned, with a priority"): the assignee's roll
    /// handle only while their own role in the preview's project opens its previews
    /// ([`crate::ports::Visitors::opens`], asked on every read), so someone who left the project,
    /// or whose role stopped opening its previews, is nobody's assignee from then on, whatever
    /// was kept. The priority is the note's own and stays. One read of what's kept for all of
    /// them, and one lookup per person and project.
    pub async fn assignments<'a>(&self, rows: impl IntoIterator<Item = &'a Row>) -> Result<HashMap<(String, String), (Option<String>, Option<crate::notes::Priority>)>> {
        let projects: HashMap<String, String> = rows.into_iter().map(|r| (r.id.clone(), r.project_id.clone())).collect();
        let kept = self.store.assigned_notes_of(&projects.keys().cloned().collect::<Vec<_>>())?;
        if kept.is_empty() {
            return Ok(HashMap::new());
        }
        let people: std::collections::BTreeSet<(String, String)> = kept.iter().filter_map(|((preview, _), (user, _))| Some((user.clone()?, projects.get(preview)?.clone()))).collect();
        let visitors = self.visitors.get().cloned();
        let handles: HashMap<(String, String), String> = tokio::task::spawn_blocking(move || {
            let Some(v) = visitors else { return HashMap::new() };
            people.into_iter().filter(|(user, project)| v.opens(user, project)).filter_map(|(user, project)| Some(v.names_of(&user).ok()?.handle).filter(|h| !h.is_empty()).map(|h| ((user, project), h))).collect()
        })
        .await
        .map_err(|e| Error::Internal(format!("reading who notes are assigned to: {e}")))?;
        Ok(kept
            .into_iter()
            .map(|((preview, note), (user, priority))| {
                let handle = user.and_then(|u| handles.get(&(u, projects.get(&preview).cloned().unwrap_or_default())).cloned());
                ((preview, note), (handle, priority))
            })
            .collect())
    }

    /// `PUT …/{id}/notes/{note}/assignment`: note `note` of preview `id` assigned to `assignee`
    /// (a roll handle; `Some(None)`: to nobody) with `priority` (`Some(None)`: none), each `None`
    /// left as it is, by `by` (`by_user`: their account, when they're a person). What it reads as
    /// now ([`Engine::assignments`]).
    ///
    /// An assignee is one of the project's own people: an account whose own role in the preview's
    /// project opens its previews now, as a note's `@mention` reaches; anyone else is a 400 that
    /// says the same whether the handle names nobody or someone who isn't the project's. A new
    /// assignee is mailed once ([`crate::notes::Why::Assigned`], queued in the write that assigns
    /// it): never the person who assigned it, nothing when the project's `note_mail` is off, and
    /// their own `preview_mail` and role read again when it goes ([`Engine::tend_tells`]).
    pub async fn assign_note(&self, id: &str, note: &str, by: &str, by_user: Option<&str>, assignee: Option<Option<&str>>, priority: Option<Option<crate::notes::Priority>>) -> Result<(Option<String>, Option<crate::notes::Priority>)> {
        let r = self.store.row(id)?;
        let notes = self.notes_on(&r).await?;
        let n = notes.iter().find(|n| n.id == note).ok_or_else(|| Error::NotFound(format!("no note {note} on this preview")))?;
        if self.store.resolved_notes(id)?.contains(note) {
            return Err(Error::Conflict("the note is resolved: nothing of it waits on anyone".into()));
        }
        let to = match assignee {
            Some(Some(handle)) => {
                let handle = handle.trim().trim_start_matches('@').to_ascii_lowercase();
                let refused = || Error::BadRequest(format!("{handle} isn't one of this project's members who can open its previews: a note is assigned to one of them"));
                let visitors = self.visitors.get().cloned().ok_or_else(refused)?;
                let (h, project) = (handle.clone(), r.project_id.clone());
                let user = tokio::task::spawn_blocking(move || Ok::<_, anyhow::Error>(visitors.account(&h)?.filter(|user| visitors.opens(user, &project))))
                    .await
                    .map_err(|e| Error::Internal(e.to_string()))?
                    .map_err(|e| Error::Internal(format!("reading the project's members: {e:#}")))?;
                Some(Some((user.ok_or_else(refused)?, handle)))
            }
            Some(None) => Some(None),
            None => None,
        };
        let was = self.store.assigned_notes_of(std::slice::from_ref(&r.id))?.remove(&(r.id.clone(), note.to_string())).unwrap_or_default();
        // The mail to a new assignee, said before the write that decides whether it goes.
        let tell = match &to {
            Some(Some((user, _))) if by_user != Some(user.as_str()) && self.store.settings(&r.project_id)?.note_mail => {
                let at = format!("{}{}", self.store.services(&r.id).ok().and_then(|s| s.into_iter().next()).map(|s| s.url).unwrap_or_default().trim_end_matches('/'), n.path);
                let of = match (r.number, &r.branch) {
                    (Some(number), _) if r.change_id.is_some() => format!("{} #{number}", r.repo),
                    (_, Some(b)) => format!("{} {b}", r.repo),
                    _ => r.repo.clone(),
                };
                let urgency = priority.unwrap_or(was.1).map(|p| format!(", priority {}", p.as_str())).unwrap_or_default();
                let web = self.cfg.web_url.as_deref().unwrap_or("").trim_end_matches('/');
                let thread = format!("{web}/dashboard/projects/{}/previews?preview={}&fb_reply={note}", crate::visit::encode(&r.project_id), r.id);
                Some((
                    format!("{by} assigned you a note on {}'s preview", r.repo),
                    format!("{by} assigned you a note by {} on {at} of the preview of {of}{urgency}:\n\n{}\n\nIts thread in roll: {thread}\nYou're told because it was assigned to you.", n.by, n.note),
                ))
            }
            _ => None,
        };
        let user = to.as_ref().map(|t| t.as_ref().map(|(user, _)| user.as_str()));
        let (was, now) = self.store.assign_note(id, note, by, user, priority, tell.as_ref().map(|(s, t)| (s.as_str(), t.as_str())))?;
        if now.0 != was.0 {
            self.store.log(id, &match &to {
                Some(Some((_, handle))) => format!("{by} assigned a note to {handle}"),
                _ => format!("{by} unassigned a note"),
            })?;
        }
        if now.1 != was.1 {
            self.store.log(id, &match now.1 {
                Some(p) => format!("{by} set a note's priority to {}", p.as_str()),
                None => format!("{by} cleared a note's priority"),
            })?;
        }
        Ok(self.assignments([&r]).await?.remove(&(r.id.clone(), note.to_string())).unwrap_or_default())
    }

    /// What of each of `rows` waits on one person (`GET /v1/previews?for=me`; docs/previews.md,
    /// "Waiting on you"), by preview, only those with anything: it asked them to sign off at its
    /// head and they haven't (`sign_off`), its change asks them for a review
    /// of its head (roll code's review requests, by their own roll code owner:
    /// [`crate::ports::Source::review_asked`], read for sure: an error refuses), and its open
    /// notes (`open`: [`Engine::open_notes_in`] of the same rows) assigned to their account
    /// (`user`) or that mention their handle with no word of theirs after
    /// ([`crate::notes::Note::mentions_waiting`]). A note counts only in a project where their own
    /// role opens its previews now, as its mail would only reach them there. A preview being
    /// deleted waits on nobody.
    pub async fn waiting_on(&self, rows: &[Row], user: &str, names: &crate::ports::Names, open: &HashMap<String, Vec<crate::notes::Note>>) -> Result<HashMap<String, crate::notes::Waiting>> {
        let live: Vec<&Row> = rows.iter().filter(|r| r.desired != Desired::Deleted).collect();
        let mut out: HashMap<String, crate::notes::Waiting> = HashMap::new();
        let changes: Vec<String> = live.iter().filter_map(|r| r.change_id.clone()).collect();
        if let (Some(owner), false) = (names.owner.as_deref(), changes.is_empty()) {
            let asked = self.source.review_asked(&changes, owner).await.map_err(|e| Error::Internal(format!("reading who is asked to review: {e:#}")))?;
            for r in live.iter().filter(|r| r.change_id.as_ref().is_some_and(|c| asked.contains(c))) {
                out.entry(r.id.clone()).or_default().review = true;
            }
        }
        // A sign-off asked of them at its head (while the project still asks for one, and their
        // own role still opens its previews: only then would theirs count).
        let asked = self.store.sign_offs_asked_of(user)?;
        let signing: Vec<&Row> = live.iter().filter(|r| asked.iter().any(|(id, head)| *id == r.id && *head == r.head)).copied().collect();
        if !signing.is_empty() {
            let mut projects: Vec<String> = signing.iter().map(|r| r.project_id.clone()).collect();
            projects.sort();
            projects.dedup();
            projects.retain(|p| self.store.settings(p).is_ok_and(|s| s.sign_off != crate::settings::SignOffRule::Off));
            let (visitors, u) = (self.visitors.get().cloned(), user.to_string());
            let theirs: Vec<String> = tokio::task::spawn_blocking(move || match visitors {
                Some(v) => projects.into_iter().filter(|p| v.opens(&u, p)).collect(),
                None => Vec::new(),
            })
            .await
            .map_err(|e| Error::Internal(format!("reading your projects: {e}")))?;
            for r in signing.into_iter().filter(|r| theirs.contains(&r.project_id)) {
                out.entry(r.id.clone()).or_default().sign_off = true;
            }
        }
        let noted: Vec<&Row> = live.into_iter().filter(|r| open.contains_key(&r.id)).collect();
        if noted.is_empty() {
            return Ok(out);
        }
        let handle = names.handle.to_ascii_lowercase();
        // The projects where a note may wait on them (their own role opens its previews), and
        // who of those roll code counts outside the team is the project's own all the same: a
        // member whose role opens its previews mentions as a writer does ("Mentions").
        let projects: std::collections::BTreeSet<String> = noted.iter().map(|r| r.project_id.clone()).collect();
        let namers: std::collections::BTreeSet<(String, String)> =
            noted.iter().flat_map(|r| open.get(&r.id).into_iter().flatten().flat_map(|n| n.outside_namers(&handle)).map(|by| (r.project_id.clone(), by.trim_start_matches('@').to_string()))).collect();
        let (visitors, u) = (self.visitors.get().cloned(), user.to_string());
        let (theirs, team): (std::collections::HashSet<String>, std::collections::HashSet<(String, String)>) = tokio::task::spawn_blocking(move || match visitors {
            Some(v) => {
                let theirs: std::collections::HashSet<String> = projects.into_iter().filter(|p| v.opens(&u, p)).collect();
                let team = namers.into_iter().filter(|(project, by)| theirs.contains(project) && v.mentionable(by, project)).collect();
                (theirs, team)
            }
            None => Default::default(),
        })
        .await
        .map_err(|e| Error::Internal(format!("reading your projects: {e}")))?;
        let kept = self.store.assigned_notes_of(&noted.iter().map(|r| r.id.clone()).collect::<Vec<_>>())?;
        for r in noted.into_iter().filter(|r| theirs.contains(&r.project_id)) {
            let (mut assigned, mut mentions) = (0, 0);
            for n in open.get(&r.id).into_iter().flatten() {
                if kept.get(&(r.id.clone(), n.id.clone())).is_some_and(|(a, _)| a.as_deref() == Some(user)) {
                    assigned += 1;
                } else if !handle.is_empty() && n.mentions_waiting(&handle, |by| team.contains(&(r.project_id.clone(), by.trim_start_matches('@').to_string()))) {
                    mentions += 1;
                }
            }
            if assigned + mentions > 0 {
                let w = out.entry(r.id.clone()).or_default();
                (w.assigned, w.mentions) = (assigned, mentions);
            }
        }
        Ok(out)
    }

    /// A note on a change's preview was said, answered or resolved: with the project's `notes`
    /// rule on, the preview reports again at once, so `roll/notes` and roll's blocker count it
    /// (no poll; a preview of no change has neither), as it does while the rules can't be read.
    pub(crate) async fn notes_moved(&self, r: Row) {
        if r.change_id.is_some() && self.store.settings_to_show(&r.project_id).is_ok_and(|s| s.notes != crate::settings::NotesRule::Off) {
            self.report(r).await;
        }
    }

    /// roll code stored a review on `change` that is a note on its preview or a reply to one
    /// (the page's button, a guest's, a reply from the dashboard or GitHub): [`Engine::notes_moved`].
    pub async fn note_said(&self, change: &str) {
        match self.store.row_by_change(change) {
            Ok(Some(r)) => self.notes_moved(r).await,
            Ok(None) => {}
            Err(e) => tracing::warn!(change = %change, error = %e, "previews: finding a noted change's preview"),
        }
    }

    /// Whether grant `grant` (its id; `agent`: asked through roll's MCP server) may make the write
    /// into roll code that a previews route makes for it on preview `r`'s change: roll code's own
    /// route for `what`, decided by rolld's gate as that request would be
    /// ([`crate::ports::Gate`]). The change's repo is named as roll code names it now. A preview
    /// of no change writes nothing there (the routes say so themselves); with no gate to ask, no
    /// grant does.
    pub async fn grant_writes_code(&self, r: &Row, grant: &str, agent: bool, what: CodeWrite) -> bool {
        let Some(change) = r.change_id.as_deref() else { return true };
        let Some(gate) = self.gate.get() else { return false };
        let path = match what {
            CodeWrite::Comment => format!("/v1/code/changes/{change}/comments"),
            CodeWrite::Review => format!("/v1/code/changes/{change}/reviews"),
            CodeWrite::Work => {
                let repo = self.source.change(change).await.ok().flatten().map_or_else(|| r.repo.clone(), |c| c.repo);
                format!("/v1/code/repos/{repo}/work")
            }
        };
        gate.may(grant, agent, "POST", &path).await
    }

    /// [`Engine::grant_writes_code`] for a signed-in person on their session (no grant of theirs
    /// decides a write into roll code): whether `person` may make roll code's own route for
    /// `what` on preview `r`'s change themselves, as roll code decides it for them now
    /// ([`crate::ports::Source::person_writes`]). A preview of no change writes nothing there.
    pub async fn person_writes_code(&self, r: &Row, person: &roll_auth::SignedIn, what: CodeWrite) -> Result<bool> {
        let Some(change) = r.change_id.as_deref() else { return Ok(true) };
        self.source.person_writes(change, person, what).await.map_err(|e| Error::Internal(format!("{e:#}")))
    }

    /// `POST …/{id}/notes/{note}/work`: the note made a work item on its change's repo (roll
    /// code's issues, which an agent can claim; Vercel Comments' "Create issue"), labelled
    /// `preview-feedback`, its words as they are (a guest's marked as someone's outside the team,
    /// so MCP's lockdown withholds them from an agent that claims it), with where it was left;
    /// said on the change. Once a note: asked again, the same one. A preview of no change has no
    /// change to say it on, nor a tracker sync to follow it: a 409.
    pub async fn note_to_work(&self, id: &str, note: &str, by: &str) -> Result<crate::notes::NoteWork> {
        let r = self.store.row(id)?;
        let change = r.change_id.as_deref().ok_or_else(|| Error::Conflict("a work item is made from a change's preview's note: this preview has no change".into()))?;
        if let Some((number, url)) = self.store.note_work(id)?.remove(note) {
            return Ok(crate::notes::NoteWork { number, url });
        }
        let notes = self.source.feedback(change).await.map_err(|e| Error::Internal(format!("{e:#}")))?;
        let n = notes.into_iter().find(|n| n.id == note).ok_or_else(|| Error::NotFound(format!("no note {note} on this preview's change")))?;
        // One caller makes it: two at once (two clicks, the sheet and the CLI) make one item.
        match self.store.claim_note_work(id, note, by)? {
            crate::store::NoteWorkClaim::Made(number, url) => return Ok(crate::notes::NoteWork { number, url }),
            crate::store::NoteWorkClaim::Busy => return Err(Error::Conflict("its work item is being made: ask again in a moment".into())),
            crate::store::NoteWorkClaim::Mine => {}
        }
        let first = n.note.lines().find(|l| !l.trim().is_empty()).unwrap_or("A note").trim();
        let first = format!("Preview feedback: {}", first.replace('`', " "));
        let title: String = if first.chars().count() > 100 { format!("{}…", first.chars().take(99).collect::<String>()) } else { first };
        let url = self.store.services(id)?.into_iter().next().map(|s| format!("{}{}", s.url.trim_end_matches('/'), n.path)).unwrap_or_default();
        let place = if n.path.is_empty() { "/" } else { n.path.as_str() };
        let on = if n.selector.is_empty() { String::new() } else { format!(", on `{}`", n.selector.replace('`', "'")) };
        let mut body = format!("{}\n\nLeft by {} on {place} of preview {id} (change {change}){on}; made a work item by {by}.", n.note.trim(), n.by);
        if !url.is_empty() {
            body.push_str(&format!("\n\n{url}"));
        }
        let made = match self.source.work_item(change, &title, &body, &["preview-feedback"], n.outside).await {
            Ok(Some(made)) => made,
            Ok(None) => {
                self.store.set_note_work(id, note, by, None)?;
                return Err(Error::Conflict("this preview's change has no repo to make work items on".into()));
            }
            Err(e) => {
                self.store.set_note_work(id, note, by, None)?;
                return Err(Error::Internal(format!("{e:#}")));
            }
        };
        let (number, at) = made;
        self.store.set_note_work(id, note, by, Some((number, &at)))?;
        self.store.log(id, &format!("{by} made a note work item #{number}"))?;
        let said = code_control::review::preview_note::reply_body(note, &format!("Made work item #{number} from this note."));
        if let Err(e) = self.source.comment(change, &said, by, false).await {
            tracing::warn!(preview = %id, error = %e, "previews: saying a note became a work item");
        }
        Ok(crate::notes::NoteWork { number, url: at })
    }

    /// Notes whose work item (or its GitHub or Linear issue) someone who speaks for the team
    /// closed, resolved by roll and said on the change once (Marker.io's and Jam's two-way sync):
    /// only from that state, never from anyone's words; a reopen leaves the note resolved. A
    /// note sent to Jira by its automation has no work item: [`Engine::tend_tracked_notes`].
    ///
    /// Only the notes of the work items roll code's `work` events named are read, on the node
    /// that heard them (the repo's owner; the write that resolves a note decides who says so).
    /// The leader also reads every note's item each [`FIXED_NOTES_SWEPT_EVERY`], and at once when
    /// its feed lagged: an event nobody heard costs that long, never the resolve. Either way one
    /// read of the notes and one batched read of their items ([`Source::works_closed`]), and
    /// nothing at all on a pass with neither.
    ///
    /// [`Source::works_closed`]: crate::ports::Source::works_closed
    pub async fn tend_fixed_notes(&self) {
        let changed = self.source.work_changed();
        let sweep = (self.leader)() && {
            let mut at = self.fixed_notes_swept.lock();
            let due = changed.missed || at.is_none_or(|t| t.elapsed() >= FIXED_NOTES_SWEPT_EVERY);
            if due {
                *at = Some(std::time::Instant::now());
            }
            due
        };
        if sweep || changed.tracked {
            self.tend_tracked_notes().await;
        }
        if !sweep && changed.numbers.is_empty() {
            return;
        }
        let open = match self.store.open_note_work((!sweep).then_some(changed.numbers.as_slice())) {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!(error = %e, "previews: reading the notes' work items");
                return;
            }
        };
        if open.is_empty() {
            return;
        }
        let items: Vec<(String, u64)> = open.iter().map(|(_, _, change, number)| (change.clone(), *number)).collect();
        let closed = match self.source.works_closed(&items).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "previews: reading the notes' work items' state");
                return;
            }
        };
        for ((preview, note, change, _), closed) in open.into_iter().zip(closed) {
            let Some(closed) = closed else { continue };
            // Once: only the write that resolves it says so.
            match self.store.resolve_note(&preview, &note, crate::notes::ROLL) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    tracing::warn!(preview = %preview, error = %e, "previews: resolving a fixed note");
                    continue;
                }
            }
            let _ = self.store.log(&preview, &format!("roll resolved a note: {closed} closed"));
            let said = code_control::review::preview_note::reply_body(&note, &format!("Resolved by roll: {closed} closed."));
            if let Err(e) = self.source.say(&change, &said).await {
                tracing::warn!(preview = %preview, error = %e, "previews: saying a note was resolved by its fix");
            }
            if let Ok(r) = self.store.row(&preview) {
                self.notes_moved(r).await;
            }
        }
    }

    /// Notes whose own issue in the team's tracker (Jira's, kept by its id when the note was
    /// sent there) the tracker said is done: resolved by roll and said on the change once, like
    /// a work item's close. Read on the leader's sweep, and at once on the node the tracker's
    /// delivery reached; each is told back so it isn't read again.
    async fn tend_tracked_notes(&self) {
        let closed = match self.source.tracked_closed().await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "previews: reading the notes' tracker issues");
                return;
            }
        };
        for t in closed {
            let preview = match self.store.row_by_change(&t.change) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(change = %t.change, error = %e, "previews: finding a tracked note's preview");
                    continue;
                }
            };
            // Once: only the write that resolves it says so. A change with no preview left has
            // no note to resolve.
            if let Some(preview) = preview {
                match self.store.resolve_note(&preview.id, &t.note, crate::notes::ROLL) {
                    Ok(true) => {
                        let _ = self.store.log(&preview.id, &format!("roll resolved a note: {} done", t.what));
                        let said = code_control::review::preview_note::reply_body(&t.note, &format!("Resolved by roll: {} done.", t.what));
                        if let Err(e) = self.source.say(&t.change, &said).await {
                            tracing::warn!(preview = %preview.id, error = %e, "previews: saying a note was resolved by its tracker");
                        }
                        self.notes_moved(preview).await;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(preview = %preview.id, error = %e, "previews: resolving a tracked note");
                        continue;
                    }
                }
            }
            if let Err(e) = self.source.tracked_told(&t.id).await {
                tracing::warn!(error = %e, "previews: telling roll code a tracked note is resolved");
            }
        }
    }

    /// [`Engine::notes_of`] by the preview's environment name (`pv-<id>`, as roll apps knows it).
    pub async fn notes_for(&self, env: &str, path: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        match Engine::preview_of_env(env) {
            Some(id) => self.notes_of(&id, path).await,
            None => Ok(Vec::new()),
        }
    }

    /// The ids of the workspace projects `owner` (a signed-in person) is a member of: what their
    /// role lets them do in each, roll-access decides by the catalogue (previews are a member
    /// product, docs/members.md).
    pub fn projects_of(&self, owner: &str) -> Result<std::collections::HashSet<String>> {
        Ok(self.workspace.list(roll_workspace::Scope::Member(owner))?.into_iter().map(|p| p.id).collect())
    }

    /// The ids of the workspace projects `owner` owns (role `owner`): all a person reaches when no
    /// role was decided for the request (it didn't come through roll-access's gate).
    pub fn projects_owned(&self, owner: &str) -> Result<std::collections::HashSet<String>> {
        Ok(self.workspace.list(roll_workspace::Scope::Member(owner))?.into_iter().filter(|p| p.role.is_some_and(|r| r.as_str() == "owner")).map(|p| p.id).collect())
    }

    /// A workspace project, or a 404.
    pub fn workspace_project(&self, id: &str) -> Result<roll_workspace::Project> {
        Ok(self.workspace.get(roll_workspace::Scope::All, id)?)
    }

    /// A preview for `branch` of `repo` (or for change `change`), made by hand.
    pub async fn create(&self, project_id: &str, repo: &str, branch: Option<&str>, change: Option<&str>, by: &str) -> Result<(Preview, bool)> {
        let project = self.workspace.get(roll_workspace::Scope::All, project_id)?;
        // Only a repo the project stands for (`Workspace::trusts`), as for the previews it makes
        // itself: anyone may put any repo on their own canvas, and a preview builds and runs it.
        if !project.resources.iter().any(|r| r.kind == roll_workspace::Kind::Repo && r.r#ref == repo) || !self.workspace.trusts(&project, roll_workspace::Kind::Repo, repo) {
            return Err(Error::NotFound(format!("{repo} isn't in project {}", project.name)));
        }
        let s = self.store.settings(project_id)?;
        if !s.enabled {
            return Err(Error::Conflict(format!("previews are off for project {}: turn them on in its preview rules", project.name)));
        }
        let busy = self.store.rows(Some(project_id))?.iter().filter(|r| r.desired == Desired::Active && !r.is_baseline() && !matches!(r.state, State::Queued | State::AwaitingApproval)).count();
        let n = match (change, branch) {
            (Some(id), _) => {
                let c = self.source.change(id).await.map_err(|e| Error::Internal(e.to_string()))?.ok_or_else(|| Error::NotFound(format!("no change {id}")))?;
                if !self.source.same_repo(&c.repo, repo) {
                    return Err(Error::BadRequest(format!("change {id} is in {}, not {repo}", c.repo)));
                }
                if !c.open {
                    return Err(Error::Conflict(format!("change {id} has landed or closed")));
                }
                // A change has one preview: this project's is answered, another's never (it's
                // another project's, perhaps another owner's).
                if let Some(existing) = self.store.row_by_change(id)? {
                    if existing.project_id != project_id {
                        return Err(Error::Conflict(format!("change {id} already has a preview in another project")));
                    }
                    return Ok((self.store.view(existing)?, false));
                }
                self.store.undismiss(id)?;
                New {
                    project_id: project_id.to_string(),
                    key: c.github_pr.map_or_else(|| format!("c{}", c.number), |n| format!("pr{n}")),
                    project_name: project.name.clone(),
                    repo: repo.to_string(),
                    change_id: Some(c.id.clone()),
                    branch: c.branch.clone(),
                    number: Some(c.number),
                    title: c.title.clone(),
                    github_pr: c.github_pr,
                    head: c.head.clone(),
                    trusted: c.trusted,
                    state: if c.may_run() { State::Creating } else { State::AwaitingApproval },
                    expires_at: None,
                    created_by: by.to_string(),
                }
            }
            (None, Some(b)) => {
                let head = self
                    .source
                    .head(repo, Some(b))
                    .await
                    .map_err(|e| Error::Internal(e.to_string()))?
                    .ok_or_else(|| Error::NotFound(format!("{repo} has no branch {b}")))?;
                if let Some(existing) = self.store.rows(Some(project_id))?.into_iter().find(|r| r.change_id.is_none() && r.repo == repo && r.branch.as_deref() == Some(b) && r.desired == Desired::Active) {
                    return Ok((self.store.view(existing)?, false));
                }
                let now = self.store.now_ms()?;
                New {
                    project_id: project_id.to_string(),
                    key: b.to_string(),
                    project_name: project.name.clone(),
                    repo: repo.to_string(),
                    change_id: None,
                    branch: Some(b.to_string()),
                    number: None,
                    title: format!("{repo}@{b}"),
                    github_pr: None,
                    head,
                    trusted: true,
                    state: State::Creating,
                    expires_at: Some(now + s.ttl_hours as i64 * 3_600_000),
                    created_by: by.to_string(),
                }
            }
            (None, None) => return Err(Error::BadRequest("say which branch (branch) or change (change) to preview".into())),
        };
        if busy >= s.max_previews as usize {
            return Err(Error::Conflict(format!("the project has {busy} previews, its max_previews: delete one first")));
        }
        let (row, made) = self.store.create(&n)?;
        self.kick_project(project_id);
        Ok((self.store.view(row)?, made))
    }

    /// A push to a branch of a Git URL service on roll apps ([`crate::ports::GitPush`]): in each
    /// project whose canvas holds the service, the branch's preview is made (its rules allowing:
    /// previews on, the branch matching `branches`, no `[skip preview]`, room under
    /// `max_previews`), moved to the pushed sha, or deleted with its branch. The service's
    /// previews are the repo `git:<service>` with the branch: the same push twice changes
    /// nothing. Only the repository's writers move its branches, so these previews are trusted.
    ///
    /// A pull request ([`crate::ports::GitPull`]) names the preview by its title and links it.
    /// A same-repo one is its branch's preview; a fork's (`pull/<n>`) is untrusted (secrets
    /// resolve untrusted) and runs only at the head a writer approved ([`Engine::approve`]);
    /// a close deletes it. A row is never made trusted again by a later push.
    pub async fn git_push(&self, p: &crate::ports::GitPush) -> Result<()> {
        let repo = format!("git:{}", p.service);
        let fork = p.pull.as_ref().is_some_and(|pl| pl.fork);
        // The pull request's title as plain words: no control characters, at most 200 characters.
        // Invisible formatting (bidi overrides, zero-width marks) too: the title sits by Approve.
        let invisible = |c: char| c.is_control() || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
        let pull_title = p.pull.as_ref().map(|pl| pl.title.chars().map(|c| if invisible(c) { ' ' } else { c }).take(200).collect::<String>().trim().to_string());
        let projects: Vec<roll_workspace::Project> = self
            .workspace
            .list(roll_workspace::Scope::All)?
            .into_iter()
            // Anyone may put any service on their own canvas: only a project that stands for it
            // (`Workspace::trusts`) gets its pushes (its branches, titles and commits).
            .filter(|pr| pr.resources.iter().any(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == p.service) && self.workspace.trusts(pr, roll_workspace::Kind::Service, &p.service))
            .collect();
        // What the pull request's title says (`[preview]` asks, `[skip preview]`/`[no preview]`
        // skips), and whether its opener is a dependency bot the project skips (`skip_authors`).
        let says = pull_title.as_deref().and_then(title_says);
        for project in projects {
            // Whatever the push does to its previews, the project's next discovery places them
            // (its slots, its TTLs).
            self.want(&project.id);
            let rows = self.store.rows(Some(&project.id))?;
            // Rules that can't be read make no new preview and skip nobody; those there are still
            // follow their branch, and the other projects' pushes go on.
            let s = self.store.settings_to_show(&project.id)?;
            let bot = p.pull.as_ref().and_then(|pl| pl.author.as_deref()).is_some_and(|a| crate::glob::any(&s.skip_authors, a)) && says != Some(true);
            // A bot's own branch push (its pusher a `skip_authors` glob matches), before any pull
            // request: no preview to make and take back. A preview someone else's push made stays.
            let bot_push = p.pull.is_none() && p.sha.is_some() && p.pusher.as_deref().is_some_and(|a| crate::glob::any(&s.skip_authors, a));
            // A fork's pull request's preview is its number's (never a writer's branch that happens
            // to be named `pull/7`); a branch's is the branch's that no fork's pull request holds.
            let fork_of = |r: &Row| self.store.git_pull(&r.id).ok().flatten().filter(|g| g.fork).map(|g| g.number);
            let existing = rows
                .iter()
                .find(|r| {
                    r.change_id.is_none()
                        && r.repo == repo
                        && r.desired == Desired::Active
                        && match p.pull.as_ref().filter(|pl| pl.fork) {
                            Some(pl) => fork_of(r) == Some(pl.number as i64),
                            None => r.branch.as_deref() == Some(p.branch.as_str()) && fork_of(r).is_none(),
                        }
                })
                .cloned();
            // A bot's branch is pushed before its pull request opens: that push made a preview the
            // pull event takes back, and later pushes to the branch make none until it closes.
            if p.sha.is_none() || says == Some(true) {
                self.store.set_git_skip(&project.id, &repo, &p.branch, false)?;
            } else if bot_push && existing.is_none() {
                self.store.set_git_skip(&project.id, &repo, &p.branch, true)?;
                continue;
            } else if bot {
                self.store.set_git_skip(&project.id, &repo, &p.branch, true)?;
                if let Some(r) = &existing {
                    self.mark_deleted(&r.id, "its pull request's opener is in skip_authors")?;
                }
                continue;
            } else if self.store.git_skipped(&project.id, &repo, &p.branch)? {
                // A later push, or a pull event that names no opener (GitLab's when someone else
                // acted: unknown, not a person), keeps what the opening event decided.
                continue;
            }
            match (&p.sha, existing) {
                (None, Some(r)) => {
                    let why = match &p.pull {
                        Some(pl) => format!("its pull request #{} closed", pl.number),
                        None => format!("its branch {} was deleted", p.branch),
                    };
                    self.mark_deleted(&r.id, &why)?;
                }
                (None, None) => {}
                (Some(sha), Some(r)) => {
                    if let Some(pl) = &p.pull {
                        self.store.set_git_pull(&r.id, pl.number as i64, kept_url(&pl.url), pl.fork, sha)?;
                    }
                    let title = pull_title.clone().filter(|t| !t.is_empty() && *t != r.title);
                    if r.head != *sha || title.is_some() || (fork && r.trusted) {
                        let now = self.store.now_ms()?;
                        self.store.update(&r.id, |x| {
                            if let Some(t) = &title {
                                x.title = t.clone();
                            }
                            x.trusted = x.trusted && !fork;
                            if x.head != *sha {
                                x.head = sha.clone();
                                x.last_active_at = now;
                                x.next_at = 0;
                                // What kept the head before it from starting is said again if it
                                // keeps this one too.
                                x.error = None;
                                if matches!(x.state, State::Ready | State::Sleeping | State::Failed) {
                                    x.state = State::Updating;
                                }
                            }
                        })?;
                        if r.head != *sha {
                            self.store.log(&r.id, &format!("{} pushed: {}", p.branch, short(sha)))?;
                        }
                    }
                }
                (Some(sha), None) => {
                    let skip = [Some(p.message.as_str()), pull_title.as_deref()].into_iter().flatten().any(|t| title_says(t) == Some(false));
                    if !s.enabled || skip || !crate::glob::any(&s.branches, &p.branch) {
                        continue;
                    }
                    // A fork's pull request waiting for approval holds a place too: anyone can open
                    // them, and none may grow the list past `max_previews`.
                    let busy = rows.iter().filter(|r| r.desired == Desired::Active && !r.is_baseline() && !(r.state == State::Queued || (r.state == State::AwaitingApproval && !fork))).count();
                    if busy >= s.max_previews as usize {
                        continue;
                    }
                    let now = self.store.now_ms()?;
                    let name = p.url.rsplit('/').next().unwrap_or(&p.service).trim_end_matches(".git");
                    let n = New {
                        project_id: project.id.clone(),
                        key: match &p.pull {
                            Some(pl) if pl.fork => format!("pr{}", pl.number),
                            _ => p.branch.clone(),
                        },
                        project_name: project.name.clone(),
                        repo: repo.clone(),
                        change_id: None,
                        branch: Some(p.branch.clone()),
                        number: None,
                        title: pull_title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| format!("{name}@{}", p.branch)),
                        github_pr: None,
                        head: sha.clone(),
                        trusted: !fork,
                        state: if fork { State::AwaitingApproval } else { State::Creating },
                        expires_at: Some(now + s.ttl_hours as i64 * 3_600_000),
                        created_by: format!("git:{}", p.service),
                    };
                    let (row, _) = self.store.create(&n)?;
                    if let Some(pl) = &p.pull {
                        self.store.set_git_pull(&row.id, pl.number as i64, kept_url(&pl.url), pl.fork, sha)?;
                    }
                    if fork {
                        self.store.log(&row.id, &format!("pull request #{} is from a fork: it runs once a writer approves {}", p.pull.as_ref().map_or(0, |pl| pl.number), short(sha)))?;
                    }
                }
            }
        }
        self.kick();
        Ok(())
    }

    /// Whether a preview with no roll code change may run its head: a Git URL service's fork's
    /// pull request only at the head a writer approved; everything else (trusted) always.
    pub(super) fn git_head_may_run(&self, r: &Row) -> Result<bool> {
        if r.trusted {
            return Ok(true);
        }
        Ok(self.store.git_pull(&r.id)?.and_then(|g| g.approved_head).as_deref() == Some(r.head.as_str()))
    }

    /// `POST …/approve {head}`: a writer lets this head of a fork's pull request run (roll
    /// code's `approve-run` for a Git URL service's preview). Only the head the preview is at; the
    /// next push waits again.
    pub fn approve(&self, id: &str, head: &str, by: &str) -> Result<Preview> {
        // Roll only holds on roll apps for the instance (apps' #143, its gateway isolated from the
        // host's services since #240) and the build: it gets none of its secrets (#222; rolld's
        // adapter deploys nothing to a closed environment that doesn't say so) on a network of
        // its own, out only to public hosts through its proxy (#238). So a fork's head is
        // released under it.
        self.store.approve_git_pull(id, head, by)?;
        self.store.log(id, &format!("{} approved by {by}", short(head)))?;
        let r = self.store.update(id, |row| {
            row.next_at = 0;
            row.attempts = 0;
        })?;
        self.kick_project(&r.project_id);
        self.store.view(r)
    }

    /// Delete a preview. A change's preview stays deleted until the change's next push.
    pub fn delete(&self, id: &str) -> Result<Preview> {
        let row = self.store.row(id)?;
        if let Some(change) = &row.change_id {
            self.store.dismiss(change, &row.head)?;
        }
        let r = self.mark_deleted(id, "asked to")?;
        self.store.view(r)
    }

    /// Converge now (redeploy whatever isn't at the revision it should run).
    pub fn refresh(&self, id: &str) -> Result<Preview> {
        let r = self.store.update(id, |row| {
            row.next_at = 0;
            row.attempts = 0;
        })?;
        self.usage_read.lock().remove(id);
        self.kick_project(&r.project_id);
        self.store.view(r)
    }

    /// A deploy hook for `project`'s previews of `branches` (globs; `["*"]`: every one): its path,
    /// shown once (`/v1/previews/hooks/rlb_…`). `by`: who made it, by their handle; `maker`: who
    /// they are (`usr_…`; none for the operator): it works only while they may still open the
    /// project's previews, as a share link does.
    pub fn create_hook(&self, project: &str, name: &str, branches: &[String], by: &str, maker: Option<&str>) -> Result<(crate::store::Hook, String)> {
        self.workspace_project(project)?;
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(Error::BadRequest("a hook's name is 1–64 printable characters".into()));
        }
        if branches.is_empty() || branches.len() > crate::settings::MAX_BRANCH_GLOBS || branches.iter().any(|b| b.is_empty() || b.len() > 200) {
            return Err(Error::BadRequest(format!("branches: 1–{} globs of 1–200 characters", crate::settings::MAX_BRANCH_GLOBS)));
        }
        let (hook, secret) = self.store.create_hook(project, name, branches, by, maker)?;
        Ok((hook, format!("/v1/previews/hooks/{secret}")))
    }

    /// `POST /v1/previews/hooks/{secret}` (a headless CMS's publish webhook): every active preview
    /// of the hook's project whose branch a glob matches is built again at its head, with nothing
    /// cached. At most once a [`HOOK_EVERY`] (a CMS that saves often makes one rebuild, not one a
    /// save: `coalesced`). Anything but a live hook is the same 404. `from`: the caller's address,
    /// for each preview's activity. What a person made acts only at their rights now: a hook
    /// whose maker may no longer open the project's previews is deleted at its next call (the same
    /// 404), whoever calls it. A lookup that failed is a 503 that deletes and rebuilds nothing. It
    /// reads roll's accounts: call it off the async workers.
    pub fn run_hook(&self, secret: &str, from: Option<&str>) -> Result<(Vec<String>, bool)> {
        let Some(hook) = self.store.hook_by_secret(secret)? else { return Err(Error::NotFound("no such hook".into())) };
        let reaches = match hook.maker.as_deref() {
            Some(maker) => self.maker_reaches(maker, &hook.project).map_err(|e| {
                tracing::warn!(project = %hook.project, hook = %hook.id, error = %format!("{e:#}"), "previews: whether a deploy hook's maker may still open the project's previews couldn't be read");
                Error::Unavailable("whether this hook still works couldn't be checked: try again in a moment".into())
            })?,
            None => true,
        };
        if !reaches {
            self.store.delete_hook(&hook.project, &hook.id)?;
            tracing::warn!(project = %hook.project, hook = %hook.id, by = %hook.made_by, "previews: a deploy hook ended: its maker may no longer open the project's previews");
            return Err(Error::NotFound("no such hook".into()));
        }
        if !self.store.fire_hook(&hook.id, self.store.now_ms()?, HOOK_EVERY)? {
            return Ok((Vec::new(), true));
        }
        let mut rebuilt = Vec::new();
        for r in self.store.rows(Some(&hook.project))? {
            if r.desired != Desired::Active || !crate::glob::any(&hook.branches, r.branch.as_deref().unwrap_or("*")) {
                continue;
            }
            self.store.add_rebuild(&r.id)?;
            let by = from.map(|a| format!(" (from {a})")).unwrap_or_default();
            self.store.log(&r.id, &format!("built again by the deploy hook {:?}{by}", hook.name))?;
            rebuilt.push(r.id);
        }
        self.kick_project(&hook.project);
        Ok((rebuilt, false))
    }

    /// A hook secret found where it shouldn't be (roll-access's leak scanning): the hook stops
    /// working at once. Says which it was, or `None` when no live hook has it.
    pub fn revoke_leaked_hook(&self, secret: &str) -> Option<String> {
        let hook = self.store.hook_by_secret(secret).ok()??;
        self.store.delete_hook(&hook.project, &hook.id).ok()?;
        tracing::warn!(project = %hook.project, hook = %hook.id, "previews: a leaked deploy hook was revoked");
        Some(format!("previews' deploy hook {:?} of project {}", hook.name, hook.project))
    }

    /// A project's bypass secret found where it shouldn't be (roll-access's leak scanning): it
    /// stops opening the project's previews at once. Says whose it was, or `None` when it's no
    /// live one.
    pub fn revoke_leaked_bypass(&self, secret: &str) -> Option<String> {
        let project = self.store.delete_bypass_by_secret(secret).ok()??;
        tracing::warn!(project = %project, "previews: a leaked bypass secret was revoked");
        // roll apps checks the secret against its own copy of the hash (`bypass_sha256`): its
        // previews are deployed again without it, as a rotation's or a delete's are.
        if let Err(e) = self.reconverge(&project) {
            tracing::warn!(project = %project, error = %e, "previews: converging a project's previews again after its leaked bypass secret was revoked");
        }
        self.kick();
        Some(format!("previews' bypass secret of project {project}"))
    }

    /// What runs `project`'s code here can keep of its rules ([`crate::ports::Apps::can`]): what
    /// a save of its rules is checked against.
    pub async fn can(&self, project: &str) -> Result<crate::ports::Can> {
        self.apps.can(project).await.map_err(|e| Error::Internal(format!("reading what this server's runtime can keep: {e:#}")))
    }

    /// Every live preview of `project` asked to converge again (its rules or its bypass secret
    /// changed): a settled one converges on nothing by itself. [`Engine::kick`] after it.
    pub fn reconverge(&self, project: &str) -> Result<()> {
        // And discovers it first, as a change of its rules needs (a change they now match, or no
        // longer do; previews turned off).
        self.want(project);
        for r in self.store.rows(Some(project))? {
            if r.desired == Desired::Active {
                self.store.update(&r.id, |row| row.next_at = 0)?;
            }
        }
        Ok(())
    }

    /// A link to the preview for someone outside the team, open for `hours` (1–720), on its own
    /// token: the answer is the only time the link is shown. Only where the preview isn't public
    /// (`access: link` or `team`); a public one needs none.
    /// `maker`: who it is (`usr_…`, a person or the person behind their token; none for the
    /// operator): the link works only while they may still open the project's previews. Where
    /// roll apps serves the preview, its proxy asks previews about the link at every request too.
    pub fn share(&self, id: &str, hours: u32, by: &str, maker: Option<&str>, label: &str, notes: bool) -> Result<(crate::Share, String)> {
        if !(1..=KEEP_MAX_HOURS).contains(&hours) {
            return Err(Error::BadRequest(format!("hours: 1 to {KEEP_MAX_HOURS}")));
        }
        let label = label.trim();
        if label.chars().count() > 60 || label.chars().any(char::is_control) {
            return Err(Error::BadRequest("a share link's label is one line of 60 characters at most".into()));
        }
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        if !self.store.access(id)?.is_some_and(|a| a.required()) {
            return Err(Error::Conflict("the preview is public: anyone can open it without a link".into()));
        }
        let url = self.store.web_services(id)?.into_iter().next().map(|s| s.url).ok_or_else(|| Error::Conflict("the preview has no service to share yet".into()))?;
        let (share, token) = self.store.create_share(id, self.store.now_ms()? + hours as i64 * 3_600_000, by, maker, label, notes)?;
        self.store.log(id, &format!("shared for {hours} hours by {by} ({}{}{})", share.id, if label.is_empty() { String::new() } else { format!(", \"{label}\"") }, if notes { ", guests may leave notes" } else { "" }))?;
        Ok((share, format!("{}/?roll_share={token}", url.trim_end_matches('/'))))
    }

    /// `POST …/{id}/webhooks {path, label}`: a URL that lets requests to exactly `path` of the
    /// preview's first service past its privacy, its token in the query (Stripe's and GitHub's
    /// webhooks take a URL, not a header), for the preview's life or until revoked. It sets no
    /// cookie, and the service never sees the token. Only a private, trusted preview's: a fork's
    /// code would be handed what's sent to it. The URL is shown only here.
    pub async fn webhook(&self, id: &str, path: &str, by: &str, maker: Option<&str>, label: &str) -> Result<(crate::Webhook, String)> {
        // As roll apps' gate takes them too: no `.` or `..` segment, `%`, `?`, `#` or `\`, and
        // never roll's own `/__roll/` paths.
        let odd = path.split('/').any(|seg| seg == "." || seg == "..") || path.contains(['%', '?', '#', '\\']) || path == "/__roll" || path.starts_with("/__roll/");
        if !crate::settings::page_path_ok(path) || odd {
            return Err(Error::BadRequest("path: a path of the service's own, starting with / (up to 200 characters; no query, #, %, \\, quotes, spaces, . or .. segments, nor /__roll/)".into()));
        }
        let label = label.trim();
        if label.chars().count() > 60 || label.chars().any(char::is_control) {
            return Err(Error::BadRequest("a webhook URL's label is one line of 60 characters at most".into()));
        }
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        if !r.trusted {
            return Err(Error::Conflict("a preview of a pull request from a fork takes no webhook URL: its code would get what's sent to it".into()));
        }
        if !self.store.access(id)?.is_some_and(|a| a.required()) {
            return Err(Error::Conflict("the preview is public: a webhook can use its plain URL".into()));
        }
        let svc = self.store.web_services(id)?.into_iter().next().ok_or_else(|| Error::Conflict("the preview has no service yet".into()))?;
        let url = svc.url;
        let (hook, token) = self.store.create_webhook(id, &svc.name, path, by, maker, label)?;
        self.store.log(id, &format!("a webhook URL for {path} made by {by} ({}{})", hook.id, if label.is_empty() { String::new() } else { format!(", \"{label}\"") }))?;
        // A backend whose own gate serves the service (roll apps) is told at the next converge.
        let r = self.store.update(id, |row| row.next_at = 0)?;
        self.kick_project(&r.project_id);
        Ok((hook, format!("{}{path}?roll_hook={token}", url.trim_end_matches('/'))))
    }

    /// A picture the team's own tests sent (`POST /__roll/snapshot?name=&head=` on the preview's
    /// host, with the project's bypass secret; Argos's and Percy's SDKs): page `snap:<name>` of
    /// the visual review at the head the preview serves (`head`, when sent, must be that one: a
    /// test of another head isn't filed as this one's). Kept here; the preview's owner compares it
    /// at its next converge (a change's against main's, main's against the changes waiting on it)
    /// and reports it, once for every picture sent since. The head it was kept at.
    pub async fn snapshot(self: &Arc<Self>, id: &str, name: &str, head: Option<&str>, png: Vec<u8>) -> Result<String> {
        if !crate::settings::snapshot_name_ok(name) {
            return Err(Error::BadRequest("name: 1 to 80 of a-z, A-Z, 0-9, -, _, . and /".into()));
        }
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        let serves = r.build().to_string();
        if let Some(h) = head.filter(|h| !h.is_empty())
            && h != serves
            && self.source.git_commit(&r.repo, &serves).await.ok().flatten().as_deref() != Some(h)
        {
            return Err(Error::Conflict(format!("the preview serves {serves}, not {h}: send it from a test of that head")));
        }
        // Compared with the picture it replaces: CPU work, off the runtime's workers.
        let (store, pid, h, n) = (self.store.clone(), id.to_string(), serves.clone(), name.to_string());
        tokio::task::spawn_blocking(move || store.put_snapshot(&pid, &h, &n, &png)).await.map_err(|e| Error::Internal(e.to_string()))??;
        self.store.set_runtime_fact(id, "snapshots_due", Some(&true))?;
        self.store.log(id, &format!("a snapshot from the team's tests: {name}"))?;
        let r = self.store.update(id, |row| row.next_at = 0)?;
        self.kick_project(&r.project_id);
        Ok(serves)
    }

    /// An earlier push its preview no longer kept (past the last [`crate::store::PINNED_KEEP`]),
    /// started on demand from its own link's page (Vercel keeps every deployment's URL): kept
    /// again, the oldest kept push of that service going in its place, and its link starts it
    /// on the next request (on the preview's data: its own copy went when it was dropped). A
    /// trusted preview's only: a fork's earlier heads don't run.
    pub async fn restart_push(&self, gone: &crate::store::GonePush, by: &str, from: &str) -> Result<String> {
        let r = self.store.row(&gone.preview)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        if !r.trusted {
            return Err(Error::Conflict("earlier pushes of a pull request from a fork don't run".into()));
        }
        if !self.store.services(&r.id)?.iter().any(|s| s.name == gone.service) {
            return Err(Error::Conflict(format!("the preview no longer runs {}", gone.service)));
        }
        // At most once a minute a preview: each start stops another push and drops its copy.
        let now = self.store.now_ms()?;
        if self.store.runtime_fact::<i64>(&r.id, "push_restarted_at")?.is_some_and(|at| now - at < 60_000) {
            return Err(Error::Conflict("an earlier push was started again a moment ago: try again in a minute".into()));
        }
        self.store.set_runtime_fact(&r.id, "push_restarted_at", Some(&now))?;
        let domain = self.store.project_domain(&r.project_id)?;
        let evicted = self.store.pin(&r.id, &gone.service, &gone.revision, &|h| self.cfg.url_in(domain.as_ref(), h))?;
        for name in &evicted {
            self.apps.remove(&r.id, name).await.map_err(|e| Error::Internal(format!("stopping {name}: {e:#}")))?;
        }
        if !evicted.is_empty() {
            let still: std::collections::BTreeSet<String> = self.store.pinned(&r.id)?.into_iter().map(|p| p.revision).collect();
            self.drop_pinned_data_or_say(&r.id, |d| !still.contains(&d.revision)).await.map_err(|e| Error::Internal(format!("{e:#}")))?;
        }
        let url = self.store.pinned(&r.id)?.into_iter().find(|p| p.service == gone.service && p.revision == gone.revision).map(|p| p.url).unwrap_or_default();
        let short: String = gone.revision.strip_prefix("cs_").unwrap_or(&gone.revision).chars().take(10).collect();
        self.store.log(&r.id, &format!("{by} started {}'s earlier push {short} again {from}", gone.service))?;
        Ok(url)
    }

    /// `POST …/pushes/{revision}/start`: [`Self::restart_push`] from roll (the sheet, `roll
    /// preview start-push`, MCP) for one of this preview's gone pushes ([`crate::Preview::gone`])
    /// at `revision` (of `service`, needed when several services' pushes at it went). The same
    /// rules as its link's page, but the caller's grant is the gate, so a public preview's too.
    pub async fn start_push(&self, id: &str, revision: &str, service: Option<&str>, by: &str) -> Result<crate::Preview> {
        let gone: Vec<_> = self.store.gone_pushes(id)?.into_iter().filter(|(_, s, rev, _)| rev == revision && service.is_none_or(|w| w == s)).collect();
        let (host, service) = match gone.as_slice() {
            [] if self.store.pinned(id)?.iter().any(|p| p.revision == revision && service.is_none_or(|w| w == p.service)) => return Err(Error::Conflict(format!("the preview still keeps {revision}: open its link"))),
            [] => return Err(Error::NotFound(format!("no earlier push {revision} the preview no longer keeps"))),
            [(host, s, _, _)] => (host.clone(), s.clone()),
            many => return Err(Error::BadRequest(format!("pushes of {} went at {revision}: name the service", many.iter().map(|g| g.1.as_str()).collect::<Vec<_>>().join(", ")))),
        };
        if host.starts_with("apps:") {
            return Err(Error::Conflict(format!("{service} is a roll apps service: its earlier builds are roll apps' own")));
        }
        self.restart_push(&crate::store::GonePush { preview: id.to_string(), service, revision: revision.to_string(), current_url: None }, by, "from roll").await?;
        self.store.preview(id)
    }

    /// A note a guest left through share link `share` (its `notes` on): posted on the change as
    /// `guest:<name>`, its text made inert for a pull request (no mention, image or HTML), at most
    /// [`crate::notes::GUEST_PER_HOUR`] an hour per link. Its review's id.
    pub async fn guest_note(&self, id: &str, share: &crate::store::LiveShare, n: &crate::notes::GuestNote) -> Result<String> {
        if !share.notes {
            return Err(Error::Forbidden("this share link doesn't take notes".into()));
        }
        let r = self.store.row(id)?;
        let url = self.store.services(id)?.into_iter().next().map(|s| s.url).unwrap_or_default();
        let (by, body) = crate::notes::guest_body(n, &url, id, &share.label).map_err(Error::BadRequest)?;
        // Its place in the hour's ten, taken in one write before the note is made: posts at once
        // can't all pass the count.
        let slot = self.store.take_guest_slot(id, &share.id, crate::notes::GUEST_PER_HOUR)?.ok_or_else(|| Error::Conflict(format!("{} notes an hour through one share link: try again later", crate::notes::GUEST_PER_HOUR)))?;
        // A guest's words: outside the team, wherever the review is read (MCP's lockdown).
        let made = self.say_on(&r, &body, &by, true).await;
        let review = match made {
            Ok(Some(r)) => r,
            Ok(None) | Err(_) => {
                let _ = self.store.drop_guest_slot(id, &slot);
                return Err(match made {
                    Err(e) => Error::Internal(format!("{e:#}")),
                    _ => Error::Conflict("this preview takes no notes".into()),
                });
            }
        };
        self.store.fill_guest_slot(id, &slot, &review)?;
        self.store.log(id, &format!("{by} left a note through share link {}", share.id))?;
        // The picture of their tab they took, when they did: the note's, as a guest's. The note
        // stands without it (one gone past its half hour, or a fork's preview's: never taken).
        if !n.screen.is_empty()
            && r.trusted
            && let Some((image, mime)) = self.store.take_screen(id, &n.screen, &format!("share:{}", share.id))?
        {
            self.store.set_own_crop(id, &review, &image, &mime, "guest")?;
        }
        // Their own requests through roll, when the page asked for them (a fork's preview's too:
        // roll's proxy kept them, not its page).
        if !n.through.is_empty() {
            self.store.claim_requests(id, &n.through, &format!("share:{}", share.id), &review)?;
        }
        // Their session replay, when their page sent one.
        if !n.recording.is_empty() {
            self.store.claim_recording(id, &n.recording, &format!("share:{}", share.id), &review)?;
        }
        Ok(review)
    }

    /// `POST /__roll/recording`: a visitor's session replay as their page sent it with their note
    /// (`bytes`, through `service`), cleaned ([`crate::recording::clean`]: masked again, nothing
    /// active kept) and kept sealed until their note claims it (the token it answers). `None`
    /// where nothing can be kept sealed. A share link's guest's within their link's notes an
    /// hour, as a picture is. `visitor`: whose visit sent it ([`Engine::take_upload`]). A fork's
    /// preview's too: what's kept is read as untrusted data wherever it's read.
    pub async fn keep_recording(self: &Arc<Self>, id: &str, guest: Option<&crate::store::LiveShare>, visitor: &str, service: &str, bytes: Vec<u8>) -> Result<Option<String>> {
        let row = self.store.row(id)?;
        if !self.store.keeps_recordings() {
            return Ok(None);
        }
        if let Some(share) = guest {
            if !share.notes {
                return Err(Error::Forbidden("this share link doesn't take notes".into()));
            }
            let since = self.store.now_ms()? - 3_600_000;
            if self.store.guest_notes_since(id, &share.id, since)? >= crate::notes::GUEST_PER_HOUR {
                return Err(Error::Conflict(format!("{} notes an hour through one share link: try again later", crate::notes::GUEST_PER_HOUR)));
            }
        }
        self.take_upload(id, guest, visitor)?;
        let owner = guest.map_or_else(|| "team".to_string(), |s| format!("share:{}", s.id));
        let origin = self.service_origin(id, service)?;
        let hosts = self.preview_origins(id)?;
        let canvas = self.store.settings(&row.project_id)?.replay_canvas;
        // Its page's error lines and paths masked as a kept session's are (none kept without masks).
        let masks = self.masks(id).await.ok();
        let (store, id, service, visitor) = (self.store.clone(), id.to_string(), service.to_string(), visitor.to_string());
        let kept = tokio::task::spawn_blocking(move || {
            let json = crate::recording::clean(&bytes, Some(&origin), &hosts, canvas).map_err(Error::BadRequest)?;
            let json = crate::recording::for_note(&json, masks.as_deref());
            store.keep_recording(&id, &owner, &visitor, &service, &json).map(|t| t.map(|t| (t, json, id, service)))
        })
        .await
        .map_err(|e| Error::Internal(format!("reading a recording: {e}")))??;
        Ok(kept.map(|(token, json, id, service)| {
            self.keep_assets(&id, &token, &service, json);
            token
        }))
    }

    /// `POST …/notes/{note}/recording`: its reviewer's session replay (their token, from the
    /// page's button), kept as the note's. Only its author attaches one (`by`: every name the
    /// caller goes by; `None` for the operator), a token is taken once, and a note has one once.
    pub async fn attach_recording(&self, id: &str, note: &str, token: &str, by: Option<&[String]>) -> Result<()> {
        let r = self.store.row(id)?;
        self.own_note(&r, note, by).await?;
        if !self.store.claim_recording(id, token, "team", note)? {
            return Err(Error::NotFound("no such recording waiting (they wait half an hour, and a note takes one once)".into()));
        }
        Ok(())
    }

    /// `GET …/notes/{note}/recording`: a note's session replay, for whoever reads the note: only
    /// while the note is one of the preview's and nobody resolved it (one whose note is gone is
    /// dropped here). The recording's JSON, the origin of the service whose page sent it (the
    /// one place its player may load from), and whether it's a guest's.
    pub async fn note_recording(&self, id: &str, note: &str) -> Result<NoteRecording> {
        let (json, service, owner) = self.kept_recording(id, note).await?;
        let origin = self.service_origin(id, &service)?;
        Ok(NoteRecording { json, origin, guest: owner != "team" })
    }

    /// A note's kept recording (its JSON, its page's service, whose it is): only while the note
    /// is one of the preview's and nobody resolved it (one whose note is gone is dropped here).
    pub(super) async fn kept_recording(&self, id: &str, note: &str) -> Result<(String, String, String)> {
        let k = self.kept_note(id, note).await?;
        Ok((k.json, k.service, k.owner))
    }

    /// [`Engine::kept_recording`], with the token its replay assets are kept under.
    async fn kept_note(&self, id: &str, note: &str) -> Result<crate::store::KeptNoteRecording> {
        let r = self.store.row(id)?;
        let none = || Error::NotFound("that note has no session replay".into());
        let notes = self.notes_on(&r).await?;
        if !notes.iter().any(|n| n.id == note) || self.store.resolved_notes(id)?.contains(note) {
            self.store.drop_recording(id, note)?;
            return Err(none());
        }
        let (store, id2, note2) = (self.store.clone(), id.to_string(), note.to_string());
        tokio::task::spawn_blocking(move || store.note_recording(&id2, &note2)).await.map_err(|e| Error::Internal(format!("opening a recording: {e}")))??.ok_or_else(none)
    }

    /// The origin `service`'s pages are served from (the preview's first service's, for one it
    /// no longer has): the one origin a replay of them shows anything from.
    pub(super) fn service_origin(&self, id: &str, service: &str) -> Result<String> {
        let services = self.store.services(id)?;
        Ok(services.iter().find(|s| s.name == service).or_else(|| services.first()).and_then(|s| crate::runtime::origin_of(&s.url)).unwrap_or_default())
    }

    /// The origins of the preview's services, made whole as a browser makes them: where a
    /// replay's fonts are kept from (its pictures only from its page's own).
    pub(super) fn preview_origins(&self, id: &str) -> Result<Vec<String>> {
        Ok(self.store.services(id)?.iter().filter_map(|s| url_origin(&s.url)).collect())
    }

    /// `GET …/notes/{note}/recording/pictures/{n}` and `…/fonts/{n}`: the `n`th picture or font a
    /// note's session replay lists (`pictures`, `fonts`: roll's lists, made when it was kept), for
    /// whoever reads the note. As roll kept it with the recording ([`Engine::keep_assets`]), or,
    /// when it kept none there (a recording kept before, one past its budgets, one its service
    /// didn't answer then), read now through roll's own way in by [`Engine::read_asset`]'s
    /// rules. Anything else is a 404. Its type and bytes.
    pub async fn note_asset(self: &Arc<Self>, id: &str, note: &str, kind: crate::recording::assets::Kind, n: usize) -> Result<(String, Vec<u8>)> {
        let k = self.kept_note(id, note).await?;
        self.replay_asset(id, &k.token, &k.service, k.json, kind, n).await
    }

    /// The `n`th picture or font kept recording `rec` (`json`, of `service`'s pages) lists, by
    /// [`Engine::note_asset`]'s rules: a note's or a kept session's. Its 404 says why roll didn't
    /// keep it, where roll said ([`crate::store::Store::skip_replay_asset`]).
    pub(super) async fn replay_asset(&self, id: &str, rec: &str, service: &str, json: String, kind: crate::recording::assets::Kind, n: usize) -> Result<(String, Vec<u8>)> {
        use crate::recording::assets::served_as;
        let (store, id2, rec2, slot) = (self.store.clone(), id.to_string(), rec.to_string(), kind.slot(n));
        let (kept, skipped, listed) = tokio::task::spawn_blocking(move || {
            let listed = serde_json::from_str::<crate::recording::Assets>(&json).ok();
            Ok::<_, Error>((store.replay_asset(&id2, &rec2, &slot)?, store.replay_asset_skip(&id2, &rec2, &slot)?, listed))
        })
        .await
        .map_err(|e| Error::Internal(format!("opening a recording: {e}")))??;
        let none = || Error::NotFound(skipped.as_ref().map_or_else(|| "that replay shows no such picture or font".to_string(), |why| format!("roll didn't keep that one: {why}")));
        let url = listed.as_ref().and_then(|l| l.nth(kind, n)).ok_or_else(none)?;
        // Checked again as it's served: its bytes, and an SVG against the masks as they are now.
        if let Some((declared, bytes)) = kept
            && let Some(t) = served_as(kind, &declared, &bytes)
            && (t != "image/svg+xml" || self.unmasked(id, &bytes).await)
        {
            return Ok((t.to_string(), bytes));
        }
        let (t, bytes) = self.read_asset(id, service, kind, url).await.ok_or_else(none)?;
        Ok((t.to_string(), bytes))
    }

    /// One of a replay's pictures or fonts (`url`, as its recording lists it), read through
    /// roll's own way in (as `…/fetch` reads a page: past a private preview's gate, which the
    /// player's frame has no session of): a picture only from its page's own service (`service`),
    /// a font from whichever of the preview's services its URL is on. Only a GET, only a 200
    /// answered whole (all of what its `Content-Length` says) within its kind's cap, only one
    /// whose bytes are a picture or a font ([`crate::recording::assets::served_as`]), and an SVG
    /// only when it holds none of the preview's masked values (none at all when they can't be
    /// read): its text is the page's. Its type and bytes.
    pub(super) async fn read_asset(&self, id: &str, service: &str, kind: crate::recording::assets::Kind, url: &str) -> Option<(&'static str, Vec<u8>)> {
        let (declared, body) = self.fetch_asset(id, service, kind, url, kind.max()).await.ok()?;
        self.as_served(id, kind, &declared, body).await
    }

    /// `body` as [`Engine::read_asset`] serves it, its service having called it `declared`.
    async fn as_served(&self, id: &str, kind: crate::recording::assets::Kind, declared: &str, body: Vec<u8>) -> Option<(&'static str, Vec<u8>)> {
        let t = crate::recording::assets::served_as(kind, declared, &body)?;
        if t == "image/svg+xml" && !self.unmasked(id, &body).await {
            return None;
        }
        Some((t, body))
    }

    /// What one of the preview's services answered for a replay's picture or font, by
    /// [`Engine::read_asset`]'s rules, up to `most` bytes: its `Content-Type` and its body, or
    /// why there's none (`Err(true)`: it was past `most`).
    async fn fetch_asset(&self, id: &str, service: &str, kind: crate::recording::assets::Kind, url: &str, most: usize) -> std::result::Result<(String, Vec<u8>), bool> {
        use crate::recording::assets::Kind;
        let u = url::Url::parse(url).map_err(|_| false)?;
        let path = &u[url::Position::BeforePath..];
        if !crate::recording::picture_path_ok(path) {
            return Err(false);
        }
        let origin = u.origin().ascii_serialization();
        let services = self.store.services(id).map_err(|_| false)?;
        let svc = match kind {
            Kind::Picture => services.iter().find(|s| s.name == service).filter(|_| self.service_origin(id, service).ok().and_then(|o| url_origin(&o)).as_deref() == Some(origin.as_str())),
            Kind::Font => services.iter().find(|s| url_origin(&s.url).as_deref() == Some(origin.as_str())),
        }
        .ok_or(false)?;
        let access = self.store.access(id).ok().flatten().filter(|a| a.required()).map(|a| a.token);
        let f = self.apps.fetch(id, &svc.name, &svc.url, access.as_deref(), path, false, most).await.ok().flatten().ok_or(false)?;
        let header = |name: &str| f.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        let stated = header("content-length").and_then(|n| n.trim().parse::<usize>().ok());
        if f.status != 200 {
            return Err(false);
        }
        if f.truncated || stated.is_some_and(|n| n > most) {
            return Err(true);
        }
        if header("content-length").is_some_and(|_| stated != Some(f.body.len())) {
            return Err(false);
        }
        Ok((header("content-type").unwrap_or("").to_string(), f.body))
    }

    /// Whether `text`'s bytes hold none of the preview's masked values: false when they do, or
    /// the masks can't be read.
    async fn unmasked(&self, id: &str, bytes: &[u8]) -> bool {
        let (Ok(masks), Ok(text)) = (self.masks(id).await, std::str::from_utf8(bytes)) else { return false };
        code_control::ci::mask(text, &masks) == text
    }

    /// The pictures and fonts a kept recording `rec` (`json`, of `service`'s pages) lists, read as
    /// [`Engine::read_asset`] reads them, kept with it (in the background: the page that sent it
    /// isn't kept waiting), each once a preview by its digest ([`crate::store::Store::keep_replay_asset`]).
    /// Its fonts first, then its pictures, each in the order it lists them, while the recording's
    /// own [`crate::recording::MAX`] lasts (its JSON's bytes and each picture or font it shows,
    /// once) and its fonts' [`crate::recording::assets::FONT_BYTES`]. A photo past
    /// [`crate::recording::assets::PICTURE_MAX`] is shrunk to the size it was shown at, outside
    /// rolld ([`Engine::shrinker`]), and kept as any other is when it then fits; another site's
    /// font is fetched from its URL through rolld's guarded client ([`Engine::outside`]). One not
    /// kept (not read, not whole, past a budget, or past its project's: a session's) is read live
    /// when the player asks for it, but another site's font; where roll can say why, its route
    /// says so. Stops when the recording goes.
    pub(super) fn keep_assets(self: &Arc<Self>, id: &str, rec: &str, service: &str, json: String) {
        let (me, id, rec, service) = (self.clone(), id.to_string(), rec.to_string(), service.to_string());
        tokio::spawn(async move {
            if let Err(e) = me.kept_assets(&id, &rec, &service, &json).await {
                tracing::debug!(preview = %id, error = %e, "roll previews: a replay's pictures and fonts weren't kept");
            }
        });
    }

    pub(super) async fn kept_assets(&self, id: &str, rec: &str, service: &str, json: &str) -> Result<usize> {
        use crate::recording::assets::{FONT_BYTES, Kind, PICTURE_MAX, shrunk_ok};
        use futures::StreamExt as _;
        use roll_crypto::sha2::Digest as _;
        let Ok(listed) = serde_json::from_str::<crate::recording::Assets>(json) else { return Ok(0) };
        let hosts = self.preview_origins(id)?;
        let wanted: Vec<(Kind, usize, String)> = listed.fonts.iter().cloned().enumerate().map(|(n, u)| (Kind::Font, n, u)).chain(listed.pictures.iter().cloned().enumerate().map(|(n, u)| (Kind::Picture, n, u))).collect();
        let project = self.store.row(id)?.project_id;
        let (listed, hosts, project) = (&listed, &hosts, project.as_str());
        // Read in order; the photos past 1 MiB are read again and shrunk after, together.
        let mut got: Vec<(Kind, usize, ToKeep)> = Vec::new();
        {
            let mut reads = std::pin::pin!(futures::stream::iter(wanted).map(|(kind, n, url)| async move { (kind, n, self.read_to_keep(id, service, hosts, project, kind, &url).await) }).buffered(4));
            while let Some(read) = reads.next().await {
                got.push(read);
            }
        }
        // The node's shrink slot (one a project), held only around the big reads and the shrink.
        let bigs: Vec<usize> = got.iter().enumerate().filter(|(_, (_, _, r))| matches!(r, ToKeep::Big(_))).map(|(i, _)| i).collect();
        let slot = match bigs.is_empty() {
            true => None,
            false => match self.shrinks.take(project, SLOT_WAIT).await {
                Ok(slot) => Some(slot),
                Err(no) => {
                    for &at in &bigs {
                        got[at].2 = match no {
                            NoSlot::Waited => ToKeep::Skip(format!("past {}, and none of the node's photo shrinks came free within {} s", mib(PICTURE_MAX), SLOT_WAIT.as_secs())),
                            NoSlot::Closed => ToKeep::None,
                        };
                    }
                    None
                }
            },
        };
        let mut big = Vec::new();
        if slot.is_some() {
            let mut shrinking = 0;
            for at in bigs {
                let (n, ToKeep::Big(url)) = (got[at].1, &got[at].2) else { continue };
                let url = url.clone();
                got[at].2 = match self.read_big(id, service, listed, n, &url, &mut shrinking).await {
                    ToKeep::Shrink(s, key) => {
                        big.push((at, s, key));
                        ToKeep::Shrinking
                    }
                    read => read,
                };
            }
        }
        if !big.is_empty() {
            let asked: Vec<crate::recording::assets::Shrink> = big.iter().map(|(_, s, _)| s.clone()).collect();
            let made = match self.shrinker.get() {
                Some(s) => s.shrink(asked).await.map_err(|e| e.to_string()),
                None => Err("nothing here shrinks a photo".to_string()),
            };
            for (i, (at, asked, key)) in big.into_iter().enumerate() {
                let was = format!("{}, past {}", mib(asked.bytes.len()), mib(PICTURE_MAX));
                got[at].2 = match made.as_ref().map(|m| m.get(i)) {
                    Ok(Some(Ok(out))) if shrunk_ok(&asked, out) => ToKeep::Asset("image/webp", out.clone()),
                    Ok(Some(Ok(_))) => ToKeep::Skip(format!("{was}: what its shrinking made wasn't a WebP within {} at the size asked", mib(PICTURE_MAX))),
                    Ok(Some(Err(why))) => ToKeep::Skip(format!("{was}: shrunk to {} pixels at most, {why}", asked.side.saturating_sub(1))),
                    Ok(None) => ToKeep::Skip(format!("{was}: not shrunk")),
                    Err(e) => ToKeep::Skip(format!("{was}: not shrunk ({e})")),
                };
                // What the sandbox said of the photo is its own; a shrinking that broke (all of it,
                // or a page that couldn't draw it) is asked again, soon.
                match (&got[at].2, made.as_ref().map(|m| m.get(i))) {
                    (ToKeep::Asset(_, out), _) => self.comes_to(id, key, Made::Bytes(out)),
                    (ToKeep::Skip(why), Ok(Some(Err(said)))) if said == crate::runtime::SHRINK_BROKE => self.comes_to(id, key, Made::Failed(why.clone())),
                    (ToKeep::Skip(why), Ok(Some(_))) => self.comes_to(id, key, Made::Verdict(why.clone())),
                    _ => {}
                }
            }
        }
        drop(slot);
        let (mut left, mut fonts_left, mut kept) = (crate::recording::MAX.saturating_sub(json.len()), FONT_BYTES, 0);
        let mut seen = std::collections::HashSet::new();
        for (kind, n, read) in got {
            let slot = kind.slot(n);
            let (t, bytes) = match read {
                ToKeep::Asset(t, bytes) => (t, bytes),
                ToKeep::Skip(why) => {
                    let (store, id, rec) = (self.store.clone(), id.to_string(), rec.to_string());
                    tokio::task::spawn_blocking(move || store.skip_replay_asset(&id, &rec, &slot, &why)).await.map_err(|e| Error::Internal(format!("keeping a replay's picture: {e}")))??;
                    continue;
                }
                ToKeep::None | ToKeep::Big(_) | ToKeep::Shrink(..) | ToKeep::Shrinking => continue,
            };
            let digest = roll_crypto::sha2::Sha256::digest(&bytes);
            let new = !seen.contains(&digest);
            if new && (bytes.len() > left || (kind == Kind::Font && bytes.len() > fonts_left)) {
                continue;
            }
            let (store, id, rec, t) = (self.store.clone(), id.to_string(), rec.to_string(), t.to_string());
            let (got, bytes) = tokio::task::spawn_blocking(move || (store.keep_replay_asset(&id, &rec, &slot, &t, &bytes), bytes)).await.map_err(|e| Error::Internal(format!("keeping a replay's picture: {e}")))?;
            match got? {
                crate::store::AssetKept::Gone => break,
                crate::store::AssetKept::Over => {}
                crate::store::AssetKept::New | crate::store::AssetKept::Shared => {
                    kept += 1;
                    if seen.insert(digest) {
                        left -= bytes.len();
                        if kind == Kind::Font {
                            fonts_left -= bytes.len();
                        }
                    }
                }
            }
        }
        Ok(kept)
    }

    /// One of a recording's pictures or fonts as [`Engine::kept_assets`] reads it to keep: a
    /// picture or font from the preview's own services as [`Engine::read_asset`] reads it, a
    /// photo past [`crate::recording::assets::PICTURE_MAX`] left for [`Engine::read_big`]
    /// (`Big`), another site's font through rolld's guarded client ([`Engine::outside_font`]).
    async fn read_to_keep(&self, id: &str, service: &str, hosts: &[String], project: &str, kind: crate::recording::assets::Kind, url: &str) -> ToKeep {
        use crate::recording::assets::{Kind, PICTURE_MAX};
        match kind {
            Kind::Font if !url_origin(url).is_some_and(|o| hosts.contains(&o)) => self.outside_font(id, project, url).await,
            Kind::Font => self.read_asset(id, service, kind, url).await.map_or(ToKeep::None, |(t, b)| ToKeep::Asset(t, b)),
            Kind::Picture => match self.fetch_asset(id, service, kind, url, PICTURE_MAX).await {
                Ok((declared, body)) => self.as_served(id, kind, &declared, body).await.map_or(ToKeep::None, |(t, b)| ToKeep::Asset(t, b)),
                Err(false) => ToKeep::None,
                Err(true) => ToKeep::Big(url.to_string()),
            },
        }
    }

    /// A recording's photo `n` past [`crate::recording::assets::PICTURE_MAX`], read again up to
    /// [`crate::recording::assets::SHRINK_IN_MAX`] (the caller holding the node's shrink slot) to
    /// be shrunk to the size the recording shows it at
    /// ([`crate::recording::assets::big_picture`]), once a preview ([`Engine::came_to`]) and only
    /// while the recording's [`crate::recording::assets::SHRINK_AT_MOST`] shrinks last
    /// (`shrinking`: how many it has).
    async fn read_big(&self, id: &str, service: &str, listed: &crate::recording::Assets, n: usize, url: &str, shrinking: &mut usize) -> ToKeep {
        use crate::recording::assets::{Kind, PICTURE_MAX, SHRINK_AT_MOST, SHRINK_IN_MAX, big_picture, served_as};
        use roll_crypto::sha2::Digest as _;
        let past = || ToKeep::Skip(format!("past {}, and past the {SHRINK_AT_MOST} photos a recording has shrunk", mib(PICTURE_MAX)));
        if *shrinking >= SHRINK_AT_MOST {
            return past();
        }
        let (declared, body) = match self.fetch_asset(id, service, Kind::Picture, url, SHRINK_IN_MAX).await {
            Ok(read) => read,
            Err(true) => return ToKeep::Skip(format!("past the {} a photo is read at to be shrunk", mib(SHRINK_IN_MAX))),
            Err(false) => return ToKeep::None,
        };
        let s = match big_picture(&declared, &body, listed.shown(n).unwrap_or((1280, 800))) {
            Ok(s) => s,
            Err(why) => return ToKeep::Skip(why),
        };
        let key = format!("photo:{}:{}:{}", hex::encode(roll_crypto::sha2::Sha256::digest(&s.bytes)), s.scale.to_bits(), s.side);
        match self.came_to(id, &key) {
            Some(Ok(out)) => served_as(Kind::Picture, "image/webp", &out).map_or(ToKeep::None, |t| ToKeep::Asset(t, out)),
            Some(Err(why)) => ToKeep::Skip(why),
            None => {
                *shrinking += 1;
                ToKeep::Shrink(s, key)
            }
        }
    }

    /// What source `key` came to in preview `id` before ([`Engine::comes_to`]): what was kept of
    /// it (its bytes, as the preview's replay assets keep them by digest), or why nothing was.
    /// `None`: not asked before, or what it made is no longer kept.
    /// `None` too once a failure not of its bytes is [`FAILED_FOR`] old: it's asked again.
    fn came_to(&self, id: &str, key: &str) -> Option<std::result::Result<Vec<u8>, String>> {
        let was = self.kept_from.lock().get(&(id.to_string(), key.to_string())).cloned()?;
        match was {
            CameTo::Verdict(why) => Some(Err(why)),
            CameTo::Failed(why, at) => (at.elapsed() < FAILED_FOR).then_some(Err(why)),
            CameTo::Kept(digest) => self.store.replay_asset_by_digest(id, &digest).ok().flatten().map(|(_, bytes)| Ok(bytes)),
        }
    }

    /// Tests: every failure not of a source's bytes as if [`FAILED_FOR`] had passed.
    #[cfg(test)]
    pub(crate) fn age_failures(&self) {
        for was in self.kept_from.lock().values_mut() {
            if let CameTo::Failed(_, at) = was {
                *at = at.checked_sub(FAILED_FOR).unwrap_or(*at);
            }
        }
    }

    /// Source `key` of preview `id` came to `made`: the bytes to keep, or why there are none.
    fn comes_to(&self, id: &str, key: String, made: Made<'_>) {
        let was = match made {
            Made::Bytes(bytes) => match self.store.replay_asset_digest(id, bytes) {
                Ok(Some(digest)) => CameTo::Kept(digest),
                _ => return,
            },
            Made::Verdict(why) => CameTo::Verdict(why),
            Made::Failed(why) => CameTo::Failed(why, std::time::Instant::now()),
        };
        let mut m = self.kept_from.lock();
        if m.len() >= KEPT_FROM_MAX {
            m.clear();
        }
        m.insert((id.to_string(), key), was);
    }

    /// Another site's font (`url`, a page's `https:` URL), fetched once a preview as a recording
    /// naming it is kept ([`Engine::came_to`]: what it came to the first time, kept or not, is
    /// every later recording's), never from the visitor's browser: only through rolld's guarded
    /// client ([`Engine::outside`]: public addresses, no redirects, a 2xx), at most
    /// [`crate::recording::assets::FONT_MAX`] bytes within [`OUTSIDE_FOR`], [`OUTSIDE_AT_ONCE`] on
    /// the node at once and [`OUTSIDE_A_PROJECT`] of them a project's (a slot held until the
    /// fetch's thread is done, whatever the wait; one not free within [`SLOT_WAIT`] keeps the font
    /// out, saying so), and kept only as a WOFF2, WOFF, TrueType or OpenType font by its bytes
    /// ([`crate::recording::assets::outside_font`]). A fetch that failed (a timeout, the network,
    /// the site's error) is asked again after [`FAILED_FOR`]; a font that isn't one never is.
    async fn outside_font(&self, id: &str, project: &str, url: &str) -> ToKeep {
        use crate::recording::assets::{FONT_MAX, outside_font};
        let Some(fetch) = self.outside.get().cloned() else { return ToKeep::Skip("nothing here fetches another site's font".into()) };
        let key = format!("font:{url}");
        let was = |out: std::result::Result<Vec<u8>, String>| match out {
            Ok(body) => outside_font(&body).map_or(ToKeep::None, |t| ToKeep::Asset(t, body)),
            Err(why) => ToKeep::Skip(why),
        };
        if let Some(out) = self.came_to(id, &key) {
            return was(out);
        }
        let slot = match self.outside_fetches.take(project, SLOT_WAIT).await {
            Ok(slot) => slot,
            Err(NoSlot::Waited) => return ToKeep::Skip(format!("none of the node's fetches of other sites' fonts came free within {} s", SLOT_WAIT.as_secs())),
            Err(NoSlot::Closed) => return ToKeep::None,
        };
        // Another recording's fetch of it may have ended while this one waited.
        if let Some(out) = self.came_to(id, &key) {
            return was(out);
        }
        let u = url.to_string();
        let got = tokio::time::timeout(
            OUTSIDE_FOR,
            tokio::task::spawn_blocking(move || {
                let _slot = slot;
                fetch.get(&u, FONT_MAX).map_err(|e| e.to_string())
            }),
        )
        .await;
        // Whether it's what the font's bytes are (kept as long as the preview), or a failure.
        let (out, of_bytes) = match got {
            Ok(Ok(Ok(body))) => match outside_font(&body) {
                Some(_) => (Ok(body), true),
                None => (Err("its site's answer isn't a WOFF2, WOFF, TrueType or OpenType font within 384 KiB".to_string()), true),
            },
            Ok(Ok(Err(e))) => (Err(format!("its site's font wasn't fetched: {e}")), false),
            Ok(Err(e)) => return ToKeep::Skip(format!("its site's font wasn't fetched: {e}")),
            Err(_) => (Err(format!("its site didn't answer within {} s", OUTSIDE_FOR.as_secs())), false),
        };
        let made = match &out {
            Ok(body) => Made::Bytes(body),
            Err(why) if of_bytes => Made::Verdict(why.clone()),
            Err(why) => Made::Failed(why.clone()),
        };
        self.comes_to(id, key, made);
        was(out)
    }

    /// `POST /__roll/draft`: a note as a team reviewer's page sent it (`bytes`), bounded
    /// ([`crate::notes::Draft::read`]) and kept sealed for roll's window (the token it answers),
    /// so the note itself never rides in that window's address. `None` where nothing can be
    /// kept sealed. A fork's preview's too: a draft is read as untrusted data wherever it's read,
    /// and posts nothing by itself.
    pub fn keep_draft(&self, id: &str, visitor: &str, bytes: &[u8]) -> Result<Option<String>> {
        self.store.row(id)?;
        if !self.store.keeps_drafts() {
            return Ok(None);
        }
        self.take_upload(id, None, visitor)?;
        let draft = crate::notes::Draft::read(bytes).map_err(Error::BadRequest)?;
        self.store.keep_draft(id, visitor, &draft)
    }

    /// One upload from a page of preview `id`, before it's read: counted against a share link's
    /// guests all together (`guest`), or the team visit that sent it (`visitor`: its hashed id),
    /// [`crate::notes::UPLOADS_PER_HOUR`] an hour each, and the preview's pages all together
    /// [`crate::notes::PREVIEW_UPLOADS_PER_HOUR`]. A [`Error::Conflict`] past either.
    pub(super) fn take_upload(&self, id: &str, guest: Option<&crate::store::LiveShare>, visitor: &str) -> Result<()> {
        use crate::notes::{PREVIEW_UPLOADS_PER_HOUR, UPLOADS_PER_HOUR};
        let counted = guest.map_or_else(|| format!("visit:{visitor}"), |s| format!("share:{}", s.id));
        if !self.store.take_upload(id, &counted, UPLOADS_PER_HOUR, PREVIEW_UPLOADS_PER_HOUR)? {
            return Err(Error::Conflict(format!("{UPLOADS_PER_HOUR} uploads an hour from a visit's pages, {PREVIEW_UPLOADS_PER_HOUR} from all of a preview's: try again later")));
        }
        Ok(())
    }

    /// `GET …/drafts/{draft}`: a waiting draft, for roll's window to show and post.
    pub fn note_draft(&self, id: &str, token: &str) -> Result<crate::notes::Draft> {
        self.store.row(id)?;
        self.store.draft(id, token)?.ok_or_else(|| Error::NotFound("no such draft waiting (they wait half an hour, and a note takes one once)".into()))
    }

    /// `POST …/notes/{note}/draft`: the draft became this note (posted by roll's window), so the
    /// page that sent it stops keeping the reviewer's text. Only the note's author says so
    /// (`by`: every name the caller goes by; `None` for the operator), and a token is taken once.
    pub async fn attach_draft(&self, id: &str, note: &str, token: &str, by: Option<&[String]>) -> Result<()> {
        let r = self.store.row(id)?;
        self.own_note(&r, note, by).await?;
        if !self.store.claim_draft(id, token, note)? {
            return Err(Error::NotFound("no such draft waiting (they wait half an hour, and a note takes one once)".into()));
        }
        Ok(())
    }

    /// `POST /__roll/requests`: a visitor's own requests through roll (`lines`, as the proxy that
    /// answered them kept them, newest first), kept until their note claims them (the token it
    /// answers), at most [`crate::notes::NOTE_REQUESTS`], their paths masked as the preview's
    /// request log is. `None` when there are none. A share link's guest's within their link's
    /// notes an hour, as a picture is.
    pub async fn keep_requests(&self, id: &str, guest: Option<&crate::store::LiveShare>, visitor: &str, lines: Vec<crate::RequestLine>) -> Result<Option<String>> {
        self.store.row(id)?;
        if let Some(share) = guest {
            if !share.notes {
                return Err(Error::Forbidden("this share link doesn't take notes".into()));
            }
            let since = self.store.now_ms()? - 3_600_000;
            if self.store.guest_notes_since(id, &share.id, since)? >= crate::notes::GUEST_PER_HOUR {
                return Err(Error::Conflict(format!("{} notes an hour through one share link: try again later", crate::notes::GUEST_PER_HOUR)));
            }
        }
        let mut lines = crate::notes::note_requests(lines);
        if lines.is_empty() {
            return Ok(None);
        }
        self.take_upload(id, guest, visitor)?;
        let paths = self.masked(id, lines.iter().map(|l| l.path.clone()).collect()).await?;
        for (l, p) in lines.iter_mut().zip(paths) {
            l.path = p;
        }
        let owner = guest.map_or_else(|| "team".to_string(), |s| format!("share:{}", s.id));
        Ok(Some(self.store.keep_requests(id, &owner, visitor, &lines)?))
    }

    /// `POST …/notes/{note}/requests`: its reviewer's own requests through roll (their token, from
    /// the page's button), kept as the note's. Only its author attaches them (`by`: every name
    /// the caller goes by; `None` for the operator), a token is taken once, and a note has them
    /// once. How many lines.
    pub async fn attach_requests(&self, id: &str, note: &str, token: &str, by: Option<&[String]>) -> Result<usize> {
        let r = self.store.row(id)?;
        self.own_note(&r, note, by).await?;
        if !self.store.claim_requests(id, token, "team", note)? {
            return Err(Error::NotFound("no such requests waiting (they wait half an hour, and a note takes them once)".into()));
        }
        Ok(self.store.note_requests(id)?.remove(note).map_or(0, |l| l.len()))
    }

    /// Each open note's own requests through roll (`GET …/notes`), by the note's id: their paths
    /// masked again as the request log's are (a value that became a secret since), and a trace
    /// named only while the preview keeps it (a request whose service sent no spans links none).
    pub async fn note_requests(&self, id: &str) -> Result<std::collections::HashMap<String, Vec<crate::RequestLine>>> {
        let mut by_note = self.store.note_requests(id)?;
        if by_note.is_empty() {
            return Ok(by_note);
        }
        let kept: std::collections::HashSet<String> = if by_note.values().flatten().any(|l| l.trace.is_some()) { self.trace_rows(id, super::traces::KEEP_MS / 60_000).await?.into_iter().map(|t| t.trace).collect() } else { Default::default() };
        for lines in by_note.values_mut() {
            let paths = self.masked(id, lines.iter().map(|l| l.path.clone()).collect()).await?;
            for (l, p) in lines.iter_mut().zip(paths) {
                l.path = p;
                l.trace = l.trace.take().filter(|t| kept.contains(t));
            }
        }
        Ok(by_note)
    }

    /// `note` is one of the preview's notes and `by` its author (every name the caller goes by;
    /// `None` for the operator): who may attach what its reviewer's page handed roll.
    pub(super) async fn own_note(&self, r: &Row, note: &str, by: Option<&[String]>) -> Result<()> {
        let notes = self.notes_on(r).await?;
        let n = notes.iter().find(|n| n.id == note).ok_or_else(|| Error::NotFound(format!("no note {note} on this preview")))?;
        let author = n.by.trim_start_matches('@');
        if by.is_some_and(|names| !names.iter().any(|b| b.trim_start_matches('@').eq_ignore_ascii_case(author))) {
            return Err(Error::Forbidden("only the note's own author attaches what their page kept for it".into()));
        }
        Ok(())
    }

    /// `POST /__roll/screen`: a picture a reviewer took of their own tab in their browser, checked
    /// ([`crate::notes::screen_ok`]) and kept until their note claims it (the token it answers):
    /// a share link's guest's within their link's notes an hour, the team's for whoever posts
    /// the note in roll ([`Engine::attach_screen`]). Never a fork's preview's ([`OWN_SCREEN_FORK`]).
    pub async fn keep_screen(&self, id: &str, guest: Option<&crate::store::LiveShare>, visitor: &str, image: Vec<u8>) -> Result<String> {
        if !self.store.row(id)?.trusted {
            return Err(Error::Forbidden(OWN_SCREEN_FORK.into()));
        }
        if let Some(share) = guest {
            if !share.notes {
                return Err(Error::Forbidden("this share link doesn't take notes".into()));
            }
            let since = self.store.now_ms()? - 3_600_000;
            if self.store.guest_notes_since(id, &share.id, since)? >= crate::notes::GUEST_PER_HOUR {
                return Err(Error::Conflict(format!("{} notes an hour through one share link: try again later", crate::notes::GUEST_PER_HOUR)));
            }
        }
        self.take_upload(id, guest, visitor)?;
        let owner = guest.map_or_else(|| "team".to_string(), |s| format!("share:{}", s.id));
        let (store, id, visitor) = (self.store.clone(), id.to_string(), visitor.to_string());
        tokio::task::spawn_blocking(move || {
            let mime = crate::notes::screen_ok(&image).map_err(Error::BadRequest)?;
            store.keep_screen(&id, &owner, &visitor, &image, mime)
        })
        .await
        .map_err(|e| Error::Internal(format!("checking a picture: {e}")))?
    }

    /// `POST …/notes/{note}/screen`: the picture its reviewer took on the page (its token, from
    /// the page's button), kept as the note's, the reviewer's own. Only its author attaches one
    /// (`by`: every name the caller goes by; `None` for the operator), and a token is taken once.
    pub async fn attach_screen(&self, id: &str, note: &str, token: &str, by: Option<&[String]>) -> Result<()> {
        let r = self.store.row(id)?;
        // Whatever token its page handed roll's window: none of a fork's preview's is a picture
        // its reviewer took.
        if !r.trusted {
            return Err(Error::Forbidden(OWN_SCREEN_FORK.into()));
        }
        self.own_note(&r, note, by).await?;
        let (image, mime) = self.store.take_screen(id, token, "team")?.ok_or_else(|| Error::NotFound("no such picture waiting (they wait half an hour)".into()))?;
        self.store.set_own_crop(id, note, &image, &mime, "team")?;
        Ok(())
    }

    /// Who a new note on preview `r` of no change tells: the branch's last pusher, as roll code
    /// said, or else the person who made the preview (roll's own previews, main's baseline and
    /// discovered ones, have no maker to tell).
    fn branch_person(&self, r: &Row) -> Option<String> {
        let pusher = r.branch.as_deref().and_then(|b| self.store.branch_pusher(&r.repo, b).ok().flatten());
        pusher.or_else(|| (r.created_by != crate::store::BASELINE_BY && !r.created_by.contains(':')).then(|| r.created_by.clone()))
    }

    /// Whom note or reply `body` by `by` on preview `r` mentions: of its first
    /// [`crate::notes::MENTIONS_MAX`] `@handle`s, those naming a person who can open the project's
    /// previews now ([`crate::ports::Visitors::mentionable`]). Words from outside the team (a share
    /// link's guest's, a reader's who can't push) mention nobody: they aren't the project's. Any
    /// other handle stays text, and nothing says whether its account exists.
    async fn mentions(&self, r: &Row, body: &str, by: &str, outside: bool) -> Vec<String> {
        let words = crate::notes::parse(body).map(|(_, _, note)| note).or_else(|| crate::notes::parse_reply(body).map(|(_, reply)| reply));
        let handles = words.map(|w| crate::notes::mentioned(&w)).unwrap_or_default();
        let Some(visitors) = self.visitors.get().cloned() else { return Vec::new() };
        if outside || by.starts_with("guest:") || handles.is_empty() {
            return Vec::new();
        }
        let project = r.project_id.clone();
        tokio::task::spawn_blocking(move || handles.into_iter().filter(|h| visitors.mentionable(h, &project)).collect()).await.unwrap_or_default()
    }

    /// Review `review` roll code just took on `change` by `by` (`body`), when it's a note or a
    /// reply on the change's preview: its `note` event (roll code keeps the note and tells the
    /// repo's webhooks and automations; previews' feed tells its own followers, roll MCP's events
    /// and webhooks), and its mail queued ([`Engine::tell`]): a note to `change_author`, a reply to
    /// `note_author` (the note's) and its thread, a resolve to `note_author`, and either to whom
    /// it mentions. `note_path`: a reply's note's page. `outside`: a reader who can't push, or a
    /// share link's guest. `mirrored`: a review that came from GitHub, whose `@handle`s are
    /// GitHub's: it mentions nobody in roll. `note_author` is the note's only when roll recorded
    /// it as one of its people's ([`crate::notes::Comment::person`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn heard_review(&self, change: &str, review: &str, by: &str, mirrored: bool, body: &str, note_path: Option<&str>, change_author: &str, note_author: Option<&str>, outside: bool) -> Result<()> {
        let Some(r) = self.store.row_by_change(change)? else { return Ok(()) };
        let Some(mut event) = crate::notes::NoteEvent::of(&r, body, by, outside, note_path) else { return Ok(()) };
        // The team, for a note's mentions and mail: someone who can push, or a person the project
        // made one of its own, whose role opens its previews (the people a note may mention),
        // though they can't push. roll code's `outside` stays as it said everywhere else (the
        // event, MCP's lockdown, verdicts).
        let team = !outside || (!mirrored && !by.starts_with("guest:") && self.opens_previews(by, &r.project_id).await);
        event.mentions = self.mentions(&r, body, by, !team || mirrored).await;
        if let Err(e) = self.store.emit_note(&r.id, review, &event) {
            tracing::warn!(change = %change, error = %e, "previews: a note's event");
        }
        // Any other reader who can't push mails nobody (else any public repo's reader could fill
        // an author's inbox); a share link's guest's note is previews' own, made within its limit.
        if !team && !by.starts_with("guest:") {
            return Ok(());
        }
        // A reply's thread, as roll code has it now (unread, the note's author is still told).
        let thread = match crate::notes::parse_reply(body) {
            Some((to, reply)) if reply != crate::notes::RESOLVED => self.notes_on(&r).await.ok().and_then(|ns| ns.into_iter().find(|n| n.id == to)),
            _ => None,
        };
        self.tell(&r, review, by, body, &Told { author: Some(change_author), note_author, thread: thread.as_ref(), mentions: &event.mentions, outside: !team })
    }

    /// Whether `handle`'s own role in `project` opens its previews now
    /// ([`crate::ports::Visitors::mentionable`]).
    async fn opens_previews(&self, handle: &str, project: &str) -> bool {
        let Some(visitors) = self.visitors.get().cloned() else { return false };
        let (handle, project) = (handle.to_string(), project.to_string());
        tokio::task::spawn_blocking(move || visitors.mentionable(&handle, &project)).await.unwrap_or(false)
    }

    /// Mail about note or reply `review` (`body`) by `by` on preview `r` (Vercel's comment
    /// notifications): a new note to `told.author` (the change's; on a preview of no change,
    /// [`Engine::branch_person`]), a reply to the note's author and everyone in its thread (who
    /// wrote under it, whom it and its replies mention), "Resolved." to the note's author only,
    /// and a note or a reply to whom it mentions. Each person once a review, never `by`, never a
    /// guest (no account), nothing when the project's `note_mail` is off. Queued:
    /// [`Engine::tend_tells`] sends it, to each person's own address only while they can open the
    /// project's previews, so a handle written in a note reaches nobody who isn't the project's.
    fn tell(&self, r: &Row, review: &str, by: &str, body: &str, told: &Told) -> Result<()> {
        use code_control::review::preview_note;
        if !self.store.settings(&r.project_id)?.note_mail {
            return Ok(());
        }
        let page = |path: &str| format!("{}{path}", self.store.services(&r.id).ok().and_then(|s| s.into_iter().next()).map(|s| s.url).unwrap_or_default().trim_end_matches('/'));
        use crate::notes::Why;
        // (to, subject, text, why), the first reason a person is told standing: whom it mentions
        // before the change's person, so a mention counts as one under their own setting.
        let mut mail: Vec<(String, String, String, Why)> = Vec::new();
        if let Some((path, _, note)) = preview_note::parse(body) {
            let (of, answer) = match (&r.change_id, &r.branch) {
                (Some(_), _) => ("your change's preview".to_string(), "in roll, on the change, or on the page itself"),
                (None, Some(b)) => (format!("the preview of {b}"), "in roll or on the page itself"),
                (None, None) => ("its preview".to_string(), "in roll or on the page itself"),
            };
            let at = page(&path);
            let author = told.author.map(|a| (a.to_string(), format!("{by} left a note on {}'s preview", r.repo), format!("{by} left a note on {at} of {of}:\n\n{note}\n\nAnswer it {answer}."), Why::Author));
            let of = if r.change_id.is_some() { format!("the preview of {}", r.repo) } else { of };
            for m in told.mentions {
                mail.push((m.clone(), format!("{by} mentioned you in a note on {}'s preview", r.repo), format!("{by} mentioned you in a note on {at} of {of}:\n\n{note}\n\nAnswer it {answer}."), Why::Mention));
            }
            mail.extend(author);
        } else if let Some((_, reply)) = preview_note::parse_reply(body) {
            // The note's author, when roll knows them as one of its people: a GitHub login
            // (a mirrored review's) is nobody's handle here, whoever has that name in roll.
            let author = told.note_author.or(told.thread.filter(|n| n.person).map(|n| n.by.as_str()));
            if reply == crate::notes::RESOLVED {
                if let Some(author) = author {
                    mail.push((author.into(), format!("{by} resolved your note on {}'s preview", r.repo), format!("{by} resolved your note on the preview of {}.", r.repo), Why::Thread));
                }
            } else {
                for m in told.mentions {
                    mail.push((m.clone(), format!("{by} mentioned you in a reply on {}'s preview", r.repo), format!("{by} mentioned you in a reply to a note on the preview of {}:\n\n{reply}", r.repo), Why::Mention));
                }
                if let Some(author) = author {
                    mail.push((author.into(), format!("{by} replied to your note on {}'s preview", r.repo), format!("{by} replied to your note:\n\n{reply}"), Why::Thread));
                }
                // The thread: a guest's reply tells the note's author only. Its people are the
                // ones roll recorded writing in it, and whom their own words mention; never a
                // name a mirrored GitHub review carries (a login, or an `@` that is GitHub's).
                if let Some(n) = told.thread.filter(|_| !told.outside) {
                    let wrote = std::iter::once((n.person, n.outside, n.by.as_str(), n.note.as_str())).chain(n.replies.iter().map(|x| (x.person, x.outside, x.by.as_str(), x.note.as_str())));
                    let ours: Vec<(bool, &str, &str)> = wrote.filter(|(person, ..)| *person).map(|(_, outside, by, words)| (outside, by, words)).collect();
                    let people = ours.iter().map(|(_, by, _)| by.to_string());
                    let named = ours.iter().filter(|(outside, ..)| !outside).flat_map(|(_, _, words)| crate::notes::mentioned(words));
                    let (subject, text) = (format!("{by} replied to a note you're in on {}'s preview", r.repo), format!("{by} replied to a note you're in on the preview of {}:\n\n{reply}", r.repo));
                    mail.extend(people.chain(named).map(|p| (p, subject.clone(), text.clone(), Why::Thread)));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (to, subject, text, why) in mail {
            let to = to.trim_start_matches('@');
            if to.is_empty() || to == "github" || to.contains(':') || to.eq_ignore_ascii_case(by) || !seen.insert(to.to_ascii_lowercase()) {
                continue;
            }
            self.store.add_tell(&r.id, review, to, &subject, &text, why)?;
        }
        Ok(())
    }

    /// Preview `r` just failed (Vercel's failed-deployment mail; docs/previews.md, "Told when
    /// your push broke its preview"): its change's author mailed once for its head, with what
    /// failed as the sheet shows it (the error's first lines and the newest output kept for the
    /// head that didn't come up, masked as its logs are) and a link to its sheet. Queued with the
    /// mail about notes ([`Engine::tend_tells`], their own `preview_mail` and role read again when
    /// it goes: nothing when they turned it off); nothing when roll knows no person for the change.
    pub(super) async fn tell_failed(&self, r: &Row) {
        if let Err(e) = self.queue_failed(r).await {
            warn!(preview = %r.id, error = %format!("{e:#}"), "previews: queueing the mail about its failure");
        }
    }

    async fn queue_failed(&self, r: &Row) -> anyhow::Result<()> {
        if self.store.failed_told(&r.id)?.as_deref() == Some(r.head.as_str()) {
            return Ok(());
        }
        let Some(visitors) = self.visitors.get().cloned() else { return Ok(()) };
        // Their `preview_mail` is read when it goes, as a note's setting is.
        let Some(user) = self.failed_author(r, &visitors).await? else { return Ok(()) };
        let project = {
            let (v, id) = (visitors.clone(), r.project_id.clone());
            tokio::task::spawn_blocking(move || v.project_name(&id)).await?.unwrap_or_else(|| r.project_id.clone())
        };
        let line = |l: &str| l.chars().filter(|c| !c.is_control()).take(FAILED_LINE_CHARS).collect::<String>();
        let error: Vec<String> = r.error.as_deref().unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).take(FAILED_ERROR_LINES).map(line).collect();
        // The newest output kept for this head that didn't come up (a failed start, a job that
        // didn't exit 0): its end.
        let kept = self.store.kept_outputs(&r.id)?.into_iter().find(|k| !k.ok && (k.head == r.head || k.head == r.build()));
        let output = match kept {
            Some(k) => self.store.kept_output(&r.id, &k.head, Some(k.attempt), &k.what)?.map(|(k, text)| {
                let lines: Vec<&str> = text.lines().collect();
                (k.what, lines[lines.len().saturating_sub(FAILED_OUTPUT_LINES)..].iter().map(|l| line(l)).collect::<Vec<_>>())
            }),
            None => None,
        };
        // Masked as its logs are, together (kept output was masked when kept; a value that became
        // a secret since is masked now too). Unreadable masks: no details at all.
        let all = error.iter().chain(output.iter().flat_map(|(_, l)| l)).cloned().collect::<Vec<_>>();
        let (error, output) = match self.masked(&r.id, all).await {
            Ok(mut m) => {
                let rest = m.split_off(error.len().min(m.len()));
                (m, output.map(|(what, _)| (what, rest)))
            }
            Err(_) => (vec!["(its details are hidden: what to mask in them couldn't be read)".to_string()], None),
        };
        let of = match (r.number, &r.branch) {
            (Some(n), _) if r.change_id.is_some() => format!("{} #{n}", r.repo),
            (_, Some(b)) => format!("{} {b}", r.repo),
            _ => r.repo.clone(),
        };
        let head: String = r.head.chars().take(12).collect();
        let title = line(&r.title);
        let web = self.cfg.web_url.as_deref().unwrap_or("").trim_end_matches('/');
        let sheet = format!("{web}/dashboard/projects/{}/previews?preview={}", crate::visit::encode(&r.project_id), r.id);
        let mut text = format!("The preview of {of}, \"{title}\", failed at {head} in project {}.\n\nWhat failed:\n", line(&project));
        for l in &error {
            text.push_str(&format!("    {l}\n"));
        }
        if error.is_empty() {
            text.push_str("    (no error was given)\n");
        }
        if let Some((what, lines)) = output.filter(|(_, l)| !l.is_empty()) {
            text.push_str(&format!("\nThe end of its {what} output:\n"));
            for l in lines {
                text.push_str(&format!("    {l}\n"));
            }
        }
        text.push_str(&format!("\nIts sheet in roll: {sheet}\nYou're told because you pushed it."));
        self.store.add_failed_tell(&r.id, &r.head, &user, &format!("The preview of {of} failed"), &text)?;
        Ok(())
    }

    /// The account (`usr_…`) a failed preview's mail reaches, from the names `by=me` matches
    /// ([`Engine::authored_by`]): a GitHub pull request's author as GitHub checked it
    /// ([`ChangeInfo::github_login`], a GitHub login one roll account linked; another host's
    /// login reaches nobody, as roll's accounts link no other host); a roll change's own author
    /// (its roll handle, never a name a host showed) only when it's trusted, as a fork's names
    /// whoever its pusher wrote; a preview of no change, the person who made it (`created_by`).
    ///
    /// [`ChangeInfo::github_login`]: crate::ports::ChangeInfo::github_login
    async fn failed_author(&self, r: &Row, visitors: &Arc<dyn crate::ports::Visitors>) -> anyhow::Result<Option<String>> {
        enum Who {
            Handle(String),
            Github(String),
        }
        let who = match r.change_id.as_deref() {
            Some(change) => match self.source.change(change).await? {
                Some(c) => match (c.github_login(), c.own_author()) {
                    (Some(login), _) => Some(Who::Github(login.to_string())),
                    (None, Some(author)) => (c.trusted && author != "github").then(|| Who::Handle(author.trim_start_matches('@').to_string())),
                    (None, None) => None,
                },
                None => None,
            },
            None => (r.created_by != crate::store::BASELINE_BY && r.created_by != crate::store::OPERATOR).then(|| Who::Handle(r.created_by.clone())),
        };
        let v = visitors.clone();
        tokio::task::spawn_blocking(move || match who {
            Some(Who::Handle(h)) if !h.is_empty() && !h.contains(':') => v.account(&h),
            Some(Who::Github(login)) if !login.is_empty() => v.account_of_github(&login),
            _ => Ok(None),
        })
        .await?
    }

    /// Send the mail about notes that's due (a few at a time; each claimed first, so one node
    /// sends it): to the person's own address while they may open the project's previews. One
    /// that can't go now is tried again (after 1 and 5 minutes), then given up.
    pub async fn tend_tells(&self) {
        let Some(visitors) = self.visitors.get().cloned() else { return };
        let due = match self.store.claim_tells(20, 120_000) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "previews: reading the mail about notes");
                return;
            }
        };
        for t in due {
            let Ok(project) = self.store.row(&t.preview).map(|r| r.project_id) else {
                let _ = self.store.tell_done(&t.id, None);
                continue;
            };
            let (id, attempts) = (t.id.clone(), t.attempts);
            let (v, store, api) = (visitors.clone(), self.store.clone(), self.cfg.api_url.clone());
            // Their own setting as it is now (not as it was when the tell was queued), then their
            // own one-click link in the headers and the text.
            let sent = tokio::task::spawn_blocking(move || {
                use crate::notes::{Unsubscribe, Why};
                // A failed preview's and an assigned note's are to an account already (matched when
                // they were queued).
                let user = if t.why.by_account() { Some(t.to.clone()) } else { v.account(&t.to)? };
                let Some(user) = user else { return Ok(false) };
                let (wants, what, stop) = match t.why {
                    Why::Failed | Why::Assigned | Why::SignOff => (store.preview_mail(&user)?, Unsubscribe::Failed, "Stop mail about your pushes' failed previews, notes assigned to you and sign-offs asked of you"),
                    why => (store.note_mail(&user)?.wants(why), Unsubscribe::Notes, "Stop all of it"),
                };
                if !wants {
                    return Ok(false);
                }
                let link = api.as_deref().map(|api| unsubscribe_url(&store, api, &user, what)).transpose()?;
                let text = match &link {
                    Some(l) => format!("{}\n\nYour own previews mail settings in roll say what reaches you. {stop}: {l}", t.text),
                    None => format!("{}\n\nYour own previews mail settings in roll say what reaches you.", t.text),
                };
                v.mail(&user, &project, &t.subject, &text, link.as_deref())
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r: anyhow::Result<bool>| r);
            let retry = match sent {
                Ok(_) => None,
                _ if attempts >= 2 => None,
                _ => Some(self.store.now_ms().unwrap_or(0) + [60_000, 300_000][attempts.clamp(0, 1) as usize]),
            };
            let _ = self.store.tell_done(&id, retry);
        }
    }

    /// The GitHub repository a preview's repo mirrors through a connected link, if it does.
    pub async fn github_repo(&self, repo: &str) -> Option<crate::ports::GithubRepo> {
        self.source.github_repo(repo).await.ok().flatten()
    }

    /// The notes on `path` a guest of share link `share` sees: only those left through it.
    pub async fn guest_notes_of(&self, id: &str, share: &str, path: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        let mine = self.store.guest_note_ids(id, share)?;
        Ok(self.notes_of(id, path).await?.into_iter().filter(|n| mine.contains(&n.id)).collect())
    }

    /// End a share link at once.
    pub fn unshare(&self, id: &str, share: &str) -> Result<()> {
        self.store.revoke_share(id, share)?;
        self.store.log(id, &format!("share link {share} revoked"))?;
        Ok(())
    }

    /// `by` says which page the change is about (`raw`: `/checkout`; `/` for none), someone who
    /// may: a writer's `@roll preview open`, or `POST /v1/previews`' `page`. Refused
    /// (`BadRequest`, saying why) when it isn't a page of the preview ([`crate::page::check`]).
    /// The preview's link lands there from now on, its change is told (the comment's link), and
    /// its screenshots are taken once more at this head with that page first.
    pub async fn set_page(&self, id: &str, raw: &str, by: &str) -> Result<Preview> {
        let page = crate::page::check(raw).map_err(Error::BadRequest)?;
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        if self.store.page(id)?.0 != page {
            self.store.set_page(id, page.as_deref())?;
            self.store.log(id, &match &page {
                Some(p) => format!("{by} said the page this change is about: {p}"),
                None => format!("{by} said this change is about no one page: its first page again"),
            })?;
            // Taken once more at this head, that page first (a run its budget and state allow).
            self.store.set_runtime_fact(id, PAGE_RETAKE, page.as_ref())?;
            if page.is_some() && r.state == State::Ready && self.store.settings(&r.project_id)?.checks.screenshot && self.shot_due(&r).await {
                self.shots_wanted.lock().insert(r.id.clone());
                self.kick();
            }
            self.report(self.store.row(id)?).await;
        }
        self.store.preview(id)
    }

    /// Keep the preview past its TTL for `hours` from now (at most [`KEEP_MAX_HOURS`]); `0` lets
    /// its rules decide again. A landed or closed change, or a deleted project, still ends it.
    pub fn keep(&self, id: &str, hours: u32) -> Result<Preview> {
        if hours > KEEP_MAX_HOURS {
            return Err(Error::BadRequest(format!("hours: 0 to {KEEP_MAX_HOURS}")));
        }
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        let until = (hours > 0).then(|| self.store.now_ms().map(|now| now + hours as i64 * 3_600_000)).transpose()?;
        self.store.set_kept_until(id, until)?;
        self.store.log(id, &match hours {
            0 => "no longer kept: its rules decide when it goes".to_string(),
            h => format!("kept for {h} hours past its TTL"),
        })?;
        // When it goes moved: its project's next discovery says so, and keeps its due time.
        self.kick_project(&r.project_id);
        self.store.view(self.store.row(id)?)
    }

    /// `by` accepts how the change's pages look at its latest screenshot (`github.visual_review`):
    /// `page` only, or all of them; a new head needs its own. The change and its pull request
    /// say so at once.
    /// `person`: not a token's; only a person (or the operator) accepts a required one.
    /// `aliases`: every name the person goes by (their handle, their linked GitHub logins; the person a token acts for), each checked against the author as `by` is.
    /// `writer`: as [`Engine::accept_regressions`]' (a signed-in person's code owner must be the
    /// repo's; GitHub's Accept checks its own writers).
    #[allow(clippy::too_many_arguments)]
    pub async fn accept_visual(&self, id: &str, by: &str, aliases: &[String], person: bool, writer: Option<Option<&str>>, seen: Option<&str>, page: Option<&str>) -> Result<Preview> {
        let r = self.store.row(id)?;
        if r.change_id.is_none() {
            return Err(Error::BadRequest("only a change's preview has a visual review".into()));
        }
        if !person && self.store.settings(&r.project_id)?.visual_review == crate::settings::VisualReviewRule::Required {
            return Err(Error::Forbidden("a required visual review is accepted by a person, in roll, not by a token".into()));
        }
        // Not by the change's own author, as approvals aren't (and as GitHub's button isn't): its
        // author read for sure (an error refuses, it doesn't pass), and known.
        let change = r.change_id.as_deref().unwrap_or_default();
        let c = self.source.change(change).await.map_err(|e| Error::Internal(format!("reading the change's author: {e}")))?.ok_or_else(|| Error::NotFound(format!("no change {change}")))?;
        if c.author.is_empty() || c.author == "github" {
            return Err(Error::Conflict("the change's author isn't known, so nobody can be told apart from them".into()));
        }
        if std::iter::once(by).chain(aliases.iter().map(String::as_str)).any(|who| who.eq_ignore_ascii_case(&c.author) || who.eq_ignore_ascii_case(c.author.trim_start_matches('@'))) {
            return Err(Error::Forbidden("the change's own author can't accept its visual change: someone else looks at it".into()));
        }
        if let Some(owner) = writer
            && owner != Some(c.owner_id.as_str())
        {
            return Err(Error::Forbidden(format!("accepting {}'s visual change needs write access to it in roll code", r.repo)));
        }
        let head = self.store.accept_visual(id, by, seen, page)?.ok_or_else(|| Error::Conflict("the preview has no screenshot to accept yet".into()))?;
        let what = match page {
            None => "its pages look".to_string(),
            Some("") => "its first page looks".to_string(),
            Some(p) if p.starts_with("group:") => "the pages changed the same way look".to_string(),
            Some(p) => format!("{p} looks"),
        };
        self.store.log(id, &format!("{by} accepted how {what} at {}", short(&head)))?;
        self.report(r.clone()).await;
        self.store.view(self.store.row(id)?)
    }

    /// The `rows` whose change the person named `names` authored (roll code's `author` as the
    /// change's own word, or a GitHub pull request's opener as GitHub checked it, against their
    /// linked GitHub logins; another host's opener, by its login or the name it shows, is nobody
    /// in roll), or that they made by hand without a change (`created_by`):
    /// `GET /v1/previews?by=me`. Each change's author read for sure (an error refuses); a deleted
    /// change is nobody's.
    pub async fn authored_by(&self, rows: Vec<Row>, names: &crate::ports::Names) -> Result<Vec<Row>> {
        let all = names.all();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let github: Vec<&str> = names.github.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for r in rows {
            let theirs = match r.change_id.as_deref() {
                Some(change) => match self.source.change(change).await.map_err(|e| Error::Internal(format!("reading a change's author: {e}")))? {
                    Some(c) => c.own_author().is_some_and(|a| a != "github" && named(&all, a)) || c.github_login().is_some_and(|a| named(&github, a)),
                    None => false,
                },
                None => r.created_by != crate::store::BASELINE_BY && r.created_by != crate::store::OPERATOR && named(&all, &r.created_by),
            };
            if theirs {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// `by` refuses how the change's pages look at its latest screenshot (Chromatic's Deny):
    /// `page` only, or all of them, with why (one line, 200 characters at most). The review fails
    /// until a new head, or until someone accepts those pages; the change and its pull request say
    /// so at once. Anyone who could accept may refuse, a token and the change's own author too:
    /// it only holds the change back. `writer` as [`Engine::accept_visual`]'s.
    pub async fn refuse_visual(&self, id: &str, by: &str, writer: Option<Option<&str>>, seen: Option<&str>, page: Option<&str>, reason: &str) -> Result<Preview> {
        let reason = reason.trim();
        if reason.chars().count() > 200 || reason.chars().any(char::is_control) {
            return Err(Error::BadRequest("why it's refused is one line of 200 characters at most".into()));
        }
        let r = self.store.row(id)?;
        if r.change_id.is_none() {
            return Err(Error::BadRequest("only a change's preview has a visual review".into()));
        }
        if let Some(owner) = writer {
            let change = r.change_id.as_deref().unwrap_or_default();
            let c = self.source.change(change).await.map_err(|e| Error::Internal(format!("reading the change: {e}")))?.ok_or_else(|| Error::NotFound(format!("no change {change}")))?;
            if owner != Some(c.owner_id.as_str()) {
                return Err(Error::Forbidden(format!("refusing {}'s visual change needs write access to it in roll code", r.repo)));
            }
        }
        let head = self.store.refuse_visual(id, by, seen, page, reason)?.ok_or_else(|| Error::Conflict("the preview has no screenshot to refuse yet".into()))?;
        let what = match page {
            None => "its pages look".to_string(),
            Some("") => "its first page looks".to_string(),
            Some(p) if p.starts_with("group:") => "the pages changed the same way look".to_string(),
            Some(p) => format!("{p} looks"),
        };
        self.store.log(id, &format!("{by} refused how {what} at {}{}", short(&head), if reason.is_empty() { String::new() } else { format!(": {reason}") }))?;
        self.report(r.clone()).await;
        self.store.view(self.store.row(id)?)
    }

    /// Someone accepts a change's regressions against main's preview at its head (`seen`: the head
    /// they looked at; a newer one is a 409), as a visual change is accepted: not by its own author,
    /// and a required rule's only by a person.
    /// `writer`: a signed-in person's own roll code owner (`Some(None)`: they have none yet), who
    /// must be the repo's (roll code's write); `None` for the operator, an admin or a token, which
    /// the permissions catalog decides.
    pub async fn accept_regressions(&self, id: &str, by: &str, aliases: &[String], person: bool, writer: Option<Option<&str>>, seen: Option<&str>) -> Result<Preview> {
        let r = self.store.row(id)?;
        if r.change_id.is_none() {
            return Err(Error::BadRequest("only a change's preview has regressions against main".into()));
        }
        if !person && self.store.settings(&r.project_id)?.regressions == crate::settings::RegressionsRule::Required {
            return Err(Error::Forbidden("required regressions are accepted by a person, in roll, not by a token".into()));
        }
        // Its author, read for sure (an error refuses, it doesn't pass), and known.
        let change = r.change_id.as_deref().unwrap_or_default();
        let c = self.source.change(change).await.map_err(|e| Error::Internal(format!("reading the change's author: {e}")))?.ok_or_else(|| Error::NotFound(format!("no change {change}")))?;
        if c.author.is_empty() || c.author == "github" {
            return Err(Error::Conflict("the change's author isn't known, so nobody can be told apart from them".into()));
        }
        if std::iter::once(by).chain(aliases.iter().map(String::as_str)).any(|who| who.eq_ignore_ascii_case(&c.author) || who.eq_ignore_ascii_case(c.author.trim_start_matches('@'))) {
            return Err(Error::Forbidden("the change's own author can't accept its regressions: someone else looks at them".into()));
        }
        // Roll code's bar for a landing decision: someone who can write to the change's repo.
        if let Some(owner) = writer
            && owner != Some(c.owner_id.as_str())
        {
            return Err(Error::Forbidden(format!("accepting {}'s regressions needs write access to it in roll code", c.repo)));
        }
        if seen.is_some_and(|s| s != r.head) {
            return Err(Error::Conflict(format!("a newer push came in (at {}): look at it first", short(&r.head))));
        }
        // Something compared at this head to accept: what it is goes with the acceptance.
        let view = self.store.view(r.clone())?;
        let what = crate::RegressionsAccepted::of(view.slower_routes.as_ref(), view.new_errors.as_ref());
        // Routes over their budget need no comparison with main to be accepted.
        let only_budgets = view.new_errors.is_none() && view.slower_routes.as_ref().is_some_and(|s| s.routes.iter().all(|x| x.budget_ms.is_some()));
        if (!view.regressions_compared && !only_budgets) || what.is_empty() {
            return Err(Error::Conflict("nothing to accept: it has no regressions against main's preview at this push (or isn't compared yet)".into()));
        }
        let at = self.store.now_ms()?;
        self.store.set_runtime_fact(id, "regressions_accepted", Some(&crate::RegressionsAccepted { head: r.head.clone(), by: by.to_string(), at, person, what, errors_total: view.new_errors.as_ref().map_or(0, |n| n.total) }))?;
        self.store.log(id, &format!("{by} accepted its regressions against main at {}", short(&r.head)))?;
        self.report(r.clone()).await;
        self.store.view(self.store.row(id)?)
    }

    /// `GET …/{id}/data/{resource}?table=`: a look at a data branch from the sheet (Neon's Tables,
    /// Supabase's table editor): its tables, or a table's first rows, read as the branch's own
    /// role and read-only, so its masks hold. Only a branch that's ready and masked with today's
    /// rules, as `connect` gives.
    pub async fn browse(&self, id: &str, resource: &str, table: Option<&str>) -> Result<crate::Browse> {
        let (res, branch) = self.ready_masked_branch(id, resource)?;
        let b = self.brancher(res.kind).map_err(|e| Error::Conflict(format!("{e:#}")))?;
        match b.browse(&res.parent, &branch, table).await {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Err(Error::Conflict(format!("a {} branch can't be looked at here yet: connect to it (roll preview connect)", res.kind.as_str()))),
            Err(e) => Err(Error::Conflict(format!("{e:#}"))),
        }
    }

    /// One of the preview's data branches (`resource` is `kind:parent`) and its id in its
    /// product, only once it's ready and masked with today's rules, as `connect` gives it.
    fn ready_masked_branch(&self, id: &str, resource: &str) -> Result<(crate::store::ResourceRow, String)> {
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        let s = self.store.settings(&r.project_id)?;
        let res = self.store.resources(id)?.into_iter().find(|x| format!("{}:{}", x.kind.as_str(), x.parent) == resource).ok_or_else(|| Error::NotFound(format!("the preview has no data branch {resource}")))?;
        let Some(branch) = res.r#ref.clone() else { return Err(Error::Conflict("it isn't branched yet".into())) };
        if res.state != ResourceState::Ready || self.store.mask_digest(id, res.kind, &res.parent)?.unwrap_or_default() != mask_digest(&s, &res) {
            return Err(Error::Conflict("it's being made or masked: look again in a moment".into()));
        }
        Ok((res, branch))
    }

    /// `POST …/{id}/data/{resource}/query`: SQL on a data branch from the sheet (Neon's SQL
    /// editor per branch), signed in as the branch's own role, writes and all (it's the
    /// preview's copy), within [`crate::QUERY_ROWS`], [`crate::QUERY_BYTES`] and
    /// [`crate::QUERY_MS`]. Only a branch that's ready and masked, as [`Engine::browse`] reads. A
    /// fork's preview takes none: its branch holds what the fork's code made (functions,
    /// triggers), which a person's statements would run for it. Said in its activity by `who`,
    /// never the SQL or what it answered.
    pub async fn query_branch(&self, id: &str, resource: &str, sql: &str, who: &str) -> Result<crate::BranchQuery> {
        if sql.trim().is_empty() || sql.len() > crate::QUERY_SQL_BYTES {
            return Err(Error::BadRequest(format!("sql: 1 to {} bytes", crate::QUERY_SQL_BYTES)));
        }
        if !self.store.row(id)?.trusted {
            return Err(Error::Forbidden("a fork's preview takes no SQL".into()));
        }
        let (res, branch) = self.ready_masked_branch(id, resource)?;
        let b = self.brancher(res.kind).map_err(|e| Error::Conflict(format!("{e:#}")))?;
        let out = match b.query(&res.parent, &branch, sql).await {
            Ok(Some(v)) => v,
            Ok(None) => return Err(Error::Conflict(format!("a {} branch takes no SQL here: connect to it (roll preview connect)", res.kind.as_str()))),
            Err(e) => match e.downcast::<crate::ports::SqlRefused>() {
                Ok(refused) => return Err(Error::BadRequest(refused.0)),
                Err(e) => return Err(Error::Conflict(format!("{e:#}"))),
            },
        };
        self.store.log(id, &format!("{who} ran SQL on its {} branch", res.kind.as_str()))?;
        Ok(out)
    }

    /// Each data branch's connection, as the preview's services get it (Neon's connection
    /// strings), so a reviewer queries what the preview sees: the branch's own credentials (a
    /// Postgres branch's role), never the parent's or a superuser's. Read from the products each
    /// time, as converges do; nothing is stored.
    pub async fn connections(&self, id: &str) -> Result<Vec<crate::Connection>> {
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        // Only a branch that's ready and masked with today's rules: one still being masked (or
        // whose masking failed, or whose rules changed since) holds the parent's values.
        let s = self.store.settings(&r.project_id)?;
        let mut out = Vec::new();
        for res in self.store.resources(id)? {
            let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
            if res.state != ResourceState::Ready || self.store.mask_digest(id, res.kind, &res.parent)?.unwrap_or_default() != mask_digest(&s, &res) {
                continue;
            }
            let vars = b.connect(&res.parent, branch, res.kept.as_deref()).await.map_err(|e| Error::Internal(format!("connecting to the {} branch: {e:#}", res.kind.as_str())))?;
            out.push(crate::Connection { kind: res.kind, parent: res.parent.clone(), vars: vars.into_iter().collect() });
        }
        Ok(out)
    }

    /// Set (`Some`) or remove (`None`) the preview's own variables, over the project's `env`
    /// (Vercel's branch-scoped variables, Railway's per-environment ones). Its services redeploy
    /// with them. roll's own (`ROLL_*`, `PORT`) and its branches' are refused: those always win.
    pub async fn set_vars(&self, id: &str, changes: BTreeMap<String, Option<String>>) -> Result<BTreeMap<String, String>> {
        self.set_vars_as(id, changes, &crate::ports::Asker { operator: true, user: None, grant: None, mcp: false }).await
    }

    /// [`Engine::set_vars`] by `who`: a value that's a reference to another environment's key
    /// (`roll://ENV[/folder]/KEY`) needs their reveal there (the environment the previews follow
    /// needs none), and is read as them at every converge, as the rules' references are.
    pub async fn set_vars_as(&self, id: &str, changes: BTreeMap<String, Option<String>>, who: &crate::ports::Asker<'_>) -> Result<BTreeMap<String, String>> {
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted {
            return Err(Error::Conflict("the preview is being deleted".into()));
        }
        // Best effort: a preview not branched yet has no names to clash with.
        let theirs: Vec<String> = self.resource_env(id).await.map(|v| v.into_iter().map(|(k, _)| k).collect()).unwrap_or_default();
        for (k, v) in &changes {
            let well_formed = !k.is_empty() && k.len() <= 128 && !k.starts_with(|c: char| c.is_ascii_digit()) && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !well_formed {
                return Err(Error::BadRequest(format!("{k:?} isn't a variable name (letters, digits and _)")));
            }
            if k.starts_with("ROLL_") || k == "PORT" || theirs.contains(k) {
                return Err(Error::BadRequest(format!("{k} is set by roll or the preview's branches")));
            }
            if v.as_ref().is_some_and(|v| v.len() > MAX_VAR_BYTES) {
                return Err(Error::BadRequest(format!("{k}: at most {MAX_VAR_BYTES} bytes")));
            }
            // A look-alike of a reference (` roll://…`, `ROLL://…`) isn't kept as text.
            if let Some(Err(m)) = v.as_deref().map(crate::settings::check_reference) {
                return Err(Error::BadRequest(format!("{k}: {m}")));
            }
            // A reference: roll secrets' to read, as whoever set it.
            if let Some(v) = v.as_deref().filter(|v| crate::settings::is_reference(v)) {
                let reveal = self.reveal.get().ok_or_else(|| Error::BadRequest("roll:// references need roll secrets on this node".into()))?;
                let (env, folder) = reveal.place(v).map_err(|e| Error::BadRequest(format!("{k}: {e}")))?;
                let base = self.store.settings(&r.project_id)?.secrets.base;
                if env != base && !reveal.may_reveal(who, &r.project_id, &env, &folder) {
                    return Err(Error::Forbidden(format!("{k}: naming {env}'s keys needs reveal on {env} in roll secrets")));
                }
                // Only the project's rules hold a lasting approval (docs/previews.md, "Secrets").
                if env != base && reveal.asks_approval(&r.project_id, &env).map_err(|e| Error::Internal(format!("roll secrets: {e}")))? {
                    return Err(Error::Forbidden(format!(
                        "{k}: {env} asks for approved reveals, so a preview's own variable can't name its keys: put it in the project's rules (env or env_for) instead, whose save takes a lasting approval"
                    )));
                }
            }
        }
        // Masked from now on, before its services (or roll apps) are given it.
        self.add_masks(id, masks::secret_values(&[], &[], &changes.values().flatten().map(|v| (String::new(), v.clone())).collect::<Vec<_>>(), &[]));
        self.stale_masks(id);
        let vars = self.store.update_vars(id, |vars| {
            for (k, v) in &changes {
                match v {
                    Some(v) => vars.insert(k.clone(), v.clone()),
                    None => vars.remove(k),
                };
            }
            if vars.len() > MAX_VARS {
                return Err(Error::BadRequest(format!("at most {MAX_VARS} variables per preview")));
            }
            Ok(())
        })?;
        let by = who.principal();
        for (k, v) in &changes {
            let reference = v.as_deref().filter(|v| crate::settings::is_reference(v));
            self.store.set_var_ref(&r.project_id, id, k, reference.map(|x| (x, by.as_str())))?;
        }
        let names: Vec<&str> = vars.keys().map(String::as_str).collect();
        self.store.log(id, &if names.is_empty() { "its own variables removed".to_string() } else { format!("its own variables: {}", names.join(", ")) })?;
        self.store.update(id, |row| row.next_at = 0)?;
        self.kick_project(&r.project_id);
        Ok(vars)
    }

    /// Re-branch `which` (`"<kind>:<parent>"`, or every resource when empty) from the parents.
    pub fn reset(&self, id: &str, which: Vec<String>) -> Result<Preview> {
        let resources = self.store.resources(id)?;
        for w in &which {
            if !resources.iter().any(|r| format!("{}:{}", r.kind.as_str(), r.parent) == *w) {
                return Err(Error::BadRequest(format!("the preview has no resource {w}")));
            }
        }
        let which = if which.is_empty() { vec!["*".to_string()] } else { which };
        let r = self.store.update(id, |row| {
            if row.desired == Desired::Active {
                row.reset_requested = Some(which.clone());
                row.next_at = 0;
                row.attempts = 0;
                if row.state == State::Sleeping && row.error.is_some() {
                    row.state = State::Updating;
                }
            }
        })?;
        self.kick_project(&r.project_id);
        self.store.view(r)
    }

    pub async fn sleep(&self, id: &str) -> Result<Preview> {
        let r = self.store.row(id)?;
        for svc in self.store.services(id)? {
            self.apps.sleep(id, &svc.name).await;
            self.store.set_service(id, &svc.name, ServiceState::Sleeping, None, None)?;
        }
        let r = self.store.update(&r.id, |row| {
            row.asleep = true;
            if row.state == State::Ready {
                row.state = State::Sleeping;
            }
        })?;
        self.store.log(id, "put to sleep")?;
        self.report(r).await;
        self.store.preview(id)
    }

    pub async fn wake(&self, id: &str) -> Result<Preview> {
        let r = self.store.row(id)?;
        if r.desired == Desired::Deleted || matches!(r.state, State::AwaitingApproval | State::Queued | State::Deleting) {
            return Err(Error::Conflict(format!("the preview is {}: it can't be woken", r.state.as_str())));
        }
        // Put to sleep over its size cap: it stays asleep until it's reset (or the cap raised),
        // whichever way it's asked to wake (roll apps' services included, which previews' own
        // start never sees).
        let max = self.store.settings(&r.project_id)?.max_bytes;
        if let Some(bytes) = self.over_cap(id, max)? {
            return Err(Error::Conflict(format!("its branches hold {bytes} bytes, over the project's max_bytes ({max}): reset it, or raise max_bytes")));
        }
        // Asleep for the project's spent budget: a wake is someone who can write the project's
        // (the route asks that), and it stays awake. In turn with the hold putting it to sleep.
        let turn = self.budget_turn(id);
        let _turn = turn.lock().await;
        self.budget_woken(id, "woken")?;
        self.store.update(id, |row| {
            row.asleep = false;
            row.last_active_at = row.last_active_at.max(0);
        })?;
        self.store.touch(id)?;
        // Under its cap again: what was kept down may wake (as its next converge would let it).
        if self.store.runtime_fact::<bool>(id, "held_down")?.is_some() {
            for svc in self.store.services(id)? {
                self.apps.hold_down(id, &svc.name, false).await.map_err(|e| Error::Conflict(format!("{} is still kept down: {e:#}", svc.name)))?;
            }
            self.store.set_runtime_fact::<bool>(id, "held_down", None)?;
        }
        for svc in self.store.services(id)? {
            if let Err(e) = self.apps.wake(id, &svc.name).await {
                return Err(Error::Conflict(format!("{} didn't start: {e:#}", svc.name)));
            }
        }
        self.store.preview(id)
    }

    /// The bytes a preview's data holds, when they're over `max_bytes`: its branches and its
    /// earlier pushes' copies, as last read. Converge puts it to sleep then; a wake and a start
    /// (a visit) refuse it until it's reset or the cap is raised.
    pub(crate) fn over_cap(&self, id: &str, max_bytes: u64) -> Result<Option<i64>> {
        let bytes = self.store.resources(id)?.iter().map(|x| x.bytes).sum::<i64>() + self.store.pinned_usage(id)?.iter().map(|x| x.0).sum::<i64>();
        Ok((bytes as u64 > max_bytes).then_some(bytes))
    }

    /// Its latest requests through roll, newest first (on its holder, which serves them).
    /// Its paths masked as its logs are: a path is its code's to choose (`/x/<secret>`).
    pub async fn requests(&self, id: &str) -> Result<Vec<crate::RequestLine>> {
        self.store.row(id)?;
        let mut lines = self.apps.requests(id);
        if lines.is_empty() {
            return Ok(lines);
        }
        let paths = self.masked(id, lines.iter().map(|l| l.path.clone()).collect()).await?;
        for (l, p) in lines.iter_mut().zip(paths) {
            l.path = p;
        }
        Ok(lines)
    }

    /// What its services use right now (on its holder, which runs them): the running ones. Read
    /// at most once per [`METRICS_FOR`] (each read is a `docker stats` or a roll apps call per
    /// service), whoever asks.
    pub async fn metrics(&self, id: &str) -> Result<Vec<crate::ServiceMetrics>> {
        self.store.row(id)?;
        let now = self.store.now_ms()?;
        if let Some((at, m)) = self.metrics_read.lock().get(id)
            && now - at < METRICS_FOR
        {
            return Ok(m.clone());
        }
        let services = self.store.services(id)?;
        let got = futures::future::join_all(services.iter().map(|s| self.apps.metrics(id, &s.name))).await;
        let m: Vec<crate::ServiceMetrics> = services
            .into_iter()
            .zip(got)
            .filter_map(|(s, m)| m.map(|(cpu, memory_bytes)| crate::ServiceMetrics { service: s.name, cpu, memory_bytes, memory_mb: s.memory_mb }))
            .collect();
        let mut read = self.metrics_read.lock();
        read.retain(|_, (at, _)| now - *at < METRICS_FOR);
        read.insert(id.to_string(), (now, m.clone()));
        Ok(m)
    }

    /// Its services' errors in the last `minutes` ([`error_span`]), grouped, newest first (on its
    /// holder, which runs them). Titles and samples masked as its logs are, a value a cut split
    /// too ([`crate::mask_cut`]): its code can print its secrets. Its values are read only when
    /// there's an error. A fingerprint is keyed ([`Engine::error_fingerprint`]). Read at most once
    /// per [`ERRORS_FOR`] for a span, whoever asks. (roll apps answers its 50 most frequent
    /// groups a service; a `roll.toml` service's newest 50.)
    pub async fn errors(&self, id: &str, minutes: i64) -> Result<Vec<crate::ErrorGroup>> {
        self.store.row(id)?;
        let now = self.store.now_ms()?;
        let key = (id.to_string(), error_span(minutes));
        if let Some((at, g)) = self.errors_read.lock().get(&key)
            && now - at < ERRORS_FOR
        {
            return Ok(g.clone());
        }
        let masks = super::ErrorMasks::new(self, id);
        let services = self.store.services(id)?;
        let got = futures::future::join_all(services.iter().map(|s| self.apps.errors(id, &s.name, key.1, Some(&masks)))).await;
        let mut groups = Vec::new();
        for (s, gs) in services.iter().zip(got) {
            groups.extend(gs?.into_iter().map(|g| crate::ErrorGroup { service: s.name.clone(), ..g }));
        }
        groups.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(b.count.cmp(&a.count)));
        if !groups.is_empty() {
            let values = masks.values().await?;
            for g in &mut groups {
                g.title = crate::mask_cut(&g.title, values);
                g.sample = crate::mask_cut(&g.sample, values);
                g.fingerprint = self.error_fingerprint(id, &g.service, &g.fingerprint);
            }
            // A group whose newest sample names a trace the preview keeps opens it.
            // (Only when a sample names something like one: reading them asks roll apps too.)
            let named = groups.iter().any(|g| super::traces::trace_ids_in(&g.sample).next().is_some());
            let kept: std::collections::HashSet<String> = if named { self.trace_rows(id, super::traces::KEEP_MS / 60_000).await?.into_iter().map(|t| t.trace).collect() } else { Default::default() };
            if !kept.is_empty() {
                for g in &mut groups {
                    g.trace = super::traces::trace_ids_in(&g.sample).find(|t| kept.contains(t));
                }
            }
        }
        let mut read = self.errors_read.lock();
        read.retain(|_, (at, _)| now - *at < ERRORS_FOR);
        read.insert(key, (now, groups.clone()));
        Ok(groups)
    }

    /// The previews this node holds that run (a change's or a branch's): their error groups of
    /// the last hour that main's preview doesn't have (by service and fingerprint, unkeyed), kept
    /// on the record (the verdict strip, the change page, a count in the pull request's comment),
    /// the most frequent first. Main's are read once a round, and only where they can be: main's
    /// preview running (`Ready`) on this node; otherwise nothing is said rather than everything.
    /// A preview's values are read to mask titles only when its set moved; a change reports it
    /// again.
    pub async fn read_new_errors(self: &Arc<Self>) {
        use futures::StreamExt;
        let Ok(rows) = self.store.rows(None) else { return };
        let mut bases: HashMap<(String, String), Option<crate::store::Row>> = HashMap::new();
        let mut mains: HashMap<String, Option<Vec<crate::ErrorGroup>>> = HashMap::new();
        let mut work = Vec::new();
        for r in rows.into_iter().filter(|r| r.desired == Desired::Active && r.state == crate::State::Ready && (r.change_id.is_some() || r.branch.is_some())) {
            if !self.holds(&r.id).await {
                continue;
            }
            let main = match self.compared_in(&r, &mut bases).await {
                Some(b) => {
                    if !mains.contains_key(&b.id) {
                        // Asleep, its logs are still there to read (a frozen or stopped container's).
                        let read = if matches!(b.state, crate::State::Ready | crate::State::Sleeping) && self.holds(&b.id).await { self.raw_errors(&b.id).await.ok() } else { None };
                        mains.insert(b.id.clone(), read);
                    }
                    mains[&b.id].clone().map(|groups| (b, groups))
                }
                None => None,
            };
            work.push((r, main));
        }
        let kept: std::collections::HashSet<String> = work.iter().map(|(r, _)| r.id.clone()).collect();
        // Those main's preview is here to compare with: worth asking the same of both, after.
        let beside_main: Vec<crate::store::Row> = work.iter().filter(|(r, main)| main.is_some() && r.change_id.is_some()).map(|(r, _)| r.clone()).collect();
        futures::stream::iter(work).for_each_concurrent(4, |(r, main)| self.new_errors_of(r, main)).await;
        for r in beside_main {
            self.replay_unasked(&r).await;
        }
        self.new_errors_seen.lock().retain(|id, _| kept.contains(id));
    }

    /// One preview's new errors against main's groups (`None`: nothing of main's to compare with).
    async fn new_errors_of(&self, r: crate::store::Row, main: Option<(crate::store::Row, Vec<crate::ErrorGroup>)>) {
        let kept = match main {
            None => {
                self.new_errors_seen.lock().remove(&r.id);
                None
            }
            Some((base, main)) => {
                let Ok(mine) = self.raw_errors(&r.id).await else { return };
                // Compared at this head (what a required rule waits for); the change's says so.
                if self.store.set_runtime_fact(&r.id, "compared_errors", Some(&r.head)).unwrap_or(false) {
                    self.report(r.clone()).await;
                }
                let theirs: std::collections::HashSet<(&str, &str)> = main.iter().map(|g| (g.service.as_str(), g.fingerprint.as_str())).collect();
                // The same error says each preview's own names (its id, its branches, its hosts):
                // with those taken out, a title main's has too isn't new either.
                let (my_words, main_words) = (self.own_words(&r.id), self.own_words(&base.id));
                let their_titles: std::collections::HashSet<(&str, String)> = main.iter().map(|g| (g.service.as_str(), without_words(&g.title, &main_words))).collect();
                let mut new: Vec<&crate::ErrorGroup> = mine
                    .iter()
                    .filter(|g| !theirs.contains(&(g.service.as_str(), g.fingerprint.as_str())) && !their_titles.contains(&(g.service.as_str(), without_words(&g.title, &my_words))))
                    .collect();
                new.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_seen.cmp(&a.last_seen)));
                let total = new.len();
                new.truncate(crate::NewErrors::MAX);
                let seen: Vec<String> = new.iter().map(|g| format!("{}\0{}", g.service, g.fingerprint)).chain([total.to_string(), r.head.clone()]).collect();
                if self.new_errors_seen.lock().get(&r.id) == Some(&seen) {
                    return;
                }
                let kept = if total == 0 {
                    None
                } else {
                    let Ok(values) = super::ErrorMasks::new(self, &r.id).values().await.map(<[String]>::to_vec) else { return };
                    // A title was cut (at 300) before it was masked: shown only to 120, short of
                    // where a cut could have split a value.
                    let errors = new.iter().map(|g| crate::NewError { service: g.service.clone(), title: crate::mask_cut(&g.title, &values).chars().take(120).collect() }).collect();
                    Some(crate::NewErrors { branch: base.branch.clone().unwrap_or_else(|| "main".into()), total, errors, head: r.head.clone() })
                };
                self.new_errors_seen.lock().insert(r.id.clone(), seen);
                kept
            }
        };
        if self.store.set_runtime_fact(&r.id, "new_errors", kept.as_ref()).unwrap_or(false) {
            self.report(r).await;
        }
    }

    /// What differs between two previews' output for the same error: a preview's id and slug, its
    /// branches' refs and its services' hosts (each of 4 characters or more), longest first.
    fn own_words(&self, id: &str) -> Vec<String> {
        let mut words = vec![id.to_string()];
        if let Ok(r) = self.store.row(id) {
            words.push(r.slug);
        }
        words.extend(self.store.resources(id).unwrap_or_default().into_iter().filter_map(|x| x.r#ref));
        words.extend(self.store.services(id).unwrap_or_default().into_iter().map(|s| s.host));
        words.retain(|w| w.len() >= 4);
        words.sort_by_key(|w| std::cmp::Reverse(w.len()));
        words.dedup();
        words
    }

    /// Its services' error groups of the last hour as the backends group them: fingerprints
    /// unkeyed (to compare with another preview's), titles unmasked (never shown as they are).
    async fn raw_errors(&self, id: &str) -> Result<Vec<crate::ErrorGroup>> {
        let mut groups = Vec::new();
        for s in self.store.services(id)? {
            groups.extend(self.apps.errors(id, &s.name, 60, None).await?.into_iter().map(|g| crate::ErrorGroup { service: s.name.clone(), ..g }));
        }
        Ok(groups)
    }

    /// How many errors its services wrote in the last `minutes` ([`error_span`]): a list's rows.
    /// Counted from the groups [`Engine::errors`] lists, but nothing they say leaves, so nothing is
    /// masked and no values are read. Kept as long.
    pub async fn error_count(&self, id: &str, minutes: i64) -> Result<u64> {
        self.store.row(id)?;
        let now = self.store.now_ms()?;
        let key = (id.to_string(), error_span(minutes));
        if let Some((at, n)) = self.error_counts_read.lock().get(&key)
            && now - at < ERRORS_FOR
        {
            return Ok(*n);
        }
        if let Some((at, g)) = self.errors_read.lock().get(&key)
            && now - at < ERRORS_FOR
        {
            return Ok(g.iter().map(|g| g.count).sum());
        }
        let services = self.store.services(id)?;
        let got = futures::future::join_all(services.iter().map(|s| self.apps.errors(id, &s.name, key.1, None))).await;
        let mut n = 0;
        for gs in got {
            n += gs?.iter().map(|g| g.count).sum::<u64>();
        }
        let mut read = self.error_counts_read.lock();
        read.retain(|_, (at, _)| now - *at < ERRORS_FOR);
        read.insert(key, (now, n));
        Ok(n)
    }

    /// A group's fingerprint as answered: its preview, service and backend fingerprint under this
    /// process's random key, so it names the group without being a hash anyone could match
    /// against guesses of what the error said.
    fn error_fingerprint(&self, id: &str, service: &str, fingerprint: &str) -> String {
        use roll_crypto::hmac::Mac;
        let mut m = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&self.errors_key).expect("any key length");
        for part in [id, service, fingerprint] {
            m.update(part.as_bytes());
            m.update(&[0]);
        }
        hex::encode(&m.finalize().into_bytes()[..8])
    }

    pub async fn logs(&self, id: &str, service: Option<&str>, lines: usize) -> Result<(String, Vec<String>)> {
        let services = self.store.services(id)?;
        let svc = match service {
            Some(name) => services.into_iter().find(|s| s.name == name).ok_or_else(|| Error::NotFound(format!("the preview has no service {name}")))?,
            None => services.into_iter().next().ok_or_else(|| Error::NotFound("the preview has no services".into()))?,
        };
        let got = self.apps.logs(id, &svc.name, lines).await;
        Ok((svc.name.clone(), self.masked(id, got).await?))
    }

    /// A service's last `lines` and then its output as it comes, each line with whether it came on
    /// stderr. Where the product can't follow, its tail is read every [`FOLLOW_POLL`] and what's
    /// new passed on (as stdout: a tail doesn't say). Ends when the receiver is dropped (or the
    /// service's output does).
    pub async fn follow(self: &Arc<Self>, id: &str, service: Option<&str>, lines: usize) -> Result<(String, tokio::sync::mpsc::Receiver<(bool, String)>)> {
        let (name, _) = self.logs(id, service, 1).await?;
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        let (me, id, svc) = (self.clone(), id.to_string(), name.clone());
        // Every line masked on its way out (`masks.rs`), with the masks read again as they age.
        if let Some(mut from) = self.apps.follow(&id, &name, lines).await {
            tokio::spawn(async move {
                while let Some((stderr, l)) = from.recv().await {
                    let Ok(l) = me.masked(&id, vec![l]).await else { return };
                    if tx.send((stderr, l.into_iter().next().unwrap_or_default())).await.is_err() {
                        return;
                    }
                }
            });
            return Ok((name, rx));
        }
        tokio::spawn(async move {
            // The first read is what was asked for; later ones read wide, so a burst between two
            // reads isn't lost.
            let (mut seen, mut first): (Vec<String>, bool) = (Vec::new(), true);
            loop {
                let now = me.apps.logs(&id, &svc, if first { lines } else { FOLLOW_WINDOW }).await;
                let from = match resume_at(&seen, &now) {
                    Some(i) => i,
                    None => {
                        let _ = tx.send((false, "… (lines skipped: more came between two reads than a read sees)".into())).await;
                        0
                    }
                };
                let Ok(shown) = me.masked(&id, now[from..].to_vec()).await else { return };
                for l in shown {
                    if tx.send((false, l)).await.is_err() {
                        return;
                    }
                }
                if !now.is_empty() {
                    seen = now;
                }
                first = false;
                tokio::select! {
                    _ = tokio::time::sleep(FOLLOW_POLL) => {}
                    _ = tx.closed() => return,
                }
            }
        });
        Ok((name, rx))
    }
}

/// The longest a preview can be kept past its TTL in one go (30 days).
/// How long the one-click unsubscribe link in previews' mail works.
const UNSUBSCRIBE_DAYS: i64 = 90;
/// What an unsubscribe link stops: one person's mail about notes, or about their pushes' failed
/// previews, in every project, and nothing else (roll apps' links sign a scope of their own).
fn unsubscribe_scope(what: crate::notes::Unsubscribe) -> &'static str {
    match what {
        crate::notes::Unsubscribe::Notes => "previews-note-mail",
        crate::notes::Unsubscribe::Failed => "previews-failed-mail",
    }
}
/// The longest unsubscribe token read: nothing is looked up before its signature checks, so a
/// request costs one HMAC at most.
pub const UNSUBSCRIBE_MAX: usize = 1024;

/// Person `user`'s (`usr_…`) one-click unsubscribe link (RFC 8058) under rolld's public API
/// `api`: who, what it stops, until when and when their setting last changed, signed with the
/// store's key, so it works without a session on any node and stops at their next change (a
/// forwarded mail can't turn their mail off again once they've turned it back on).
fn unsubscribe_url(store: &crate::Store, api: &str, user: &str, what: crate::notes::Unsubscribe) -> Result<String> {
    use base64::Engine as _;
    let until = (store.now_ms()? + UNSUBSCRIBE_DAYS * 86_400_000).to_string();
    let changed = store.note_mail_changed(user)?.to_string();
    let parts = [user, unsubscribe_scope(what), until.as_str(), changed.as_str()];
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(parts.join("\n"));
    Ok(format!("{}/v1/previews/unsubscribe?t={body}.{}", api.trim_end_matches('/'), store.unsubscribe_mac(&parts)?))
}

impl Engine {
    /// The person (`usr_…`) an unsubscribe link is for, the moment of their settings it signs and
    /// what it stops, if roll signed it and it hasn't expired. Nothing is looked up before the
    /// signature checks: a bad link says no more than that it's bad.
    fn unsubscribe_token(&self, token: &str) -> Option<(String, i64, crate::notes::Unsubscribe)> {
        use base64::Engine as _;
        if token.len() > UNSUBSCRIBE_MAX {
            return None;
        }
        let (body, mac) = token.split_once('.')?;
        let text = String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
        let [user, scope, until, changed] = text.split('\n').collect::<Vec<_>>()[..] else { return None };
        use crate::notes::Unsubscribe;
        let what = [Unsubscribe::Notes, Unsubscribe::Failed].into_iter().find(|w| unsubscribe_scope(*w) == scope)?;
        if !crate::runtime::same(&self.store.unsubscribe_mac(&[user, scope, until, changed]).ok()?, mac) {
            return None;
        }
        let now = self.store.now_ms().ok()?;
        let changed = changed.parse::<i64>().ok()?;
        until.parse::<i64>().is_ok_and(|u| u >= now).then(|| (user.to_string(), changed, what))
    }

    /// What an unsubscribe link stops, if roll signed it, it hasn't expired, and its person's
    /// settings haven't changed since it was made (or that mail is off).
    pub fn unsubscribe_what(&self, token: &str) -> Option<crate::notes::Unsubscribe> {
        let (user, changed, what) = self.unsubscribe_token(token)?;
        self.store.unsubscribe_works(&user, changed, what).ok()?.then_some(what)
    }

    /// `POST /v1/previews/unsubscribe?t=…` (`List-Unsubscribe=One-Click`): the link's person gets
    /// none of the mail it's about from now on (previews' mail about notes, or about their
    /// pushes' failed previews; their own settings turn it back on, and end the link). What it
    /// stopped.
    pub fn unsubscribe(&self, token: &str) -> Result<crate::notes::Unsubscribe> {
        let bad = || Error::BadRequest("this unsubscribe link isn't one roll made, it expired, or the setting changed since".into());
        let (user, changed, what) = self.unsubscribe_token(token).ok_or_else(bad)?;
        if self.store.unsubscribe_mail(&user, changed, what)? { Ok(what) } else { Err(bad()) }
    }
}

/// What a failed preview's mail quotes: the error's first lines, the end of its kept output, and
/// each line's start.
const FAILED_ERROR_LINES: usize = 10;
const FAILED_OUTPUT_LINES: usize = 20;
const FAILED_LINE_CHARS: usize = 300;

pub const KEEP_MAX_HOURS: u32 = 720;
/// A preview's own variables: how many, and how long each value.
pub const MAX_VARS: usize = 100;
pub const MAX_VAR_BYTES: usize = 32 * 1024;

/// How many lines each later read of a polled log asks for.
pub const FOLLOW_WINDOW: usize = 2000;

/// How often a service that can't be followed has its tail read again.
pub const FOLLOW_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// Where in `now` (a later, possibly wider read of the same log) the lines after `before` start:
/// just past the first place `before`'s last lines (up to 20) appear in it. `None`: they don't,
/// so lines were missed. The first match, so repeated lines are passed on again rather than
/// silently dropped.
pub fn resume_at(before: &[String], now: &[String]) -> Option<usize> {
    if before.is_empty() {
        return Some(0);
    }
    let k = before.len().min(20);
    let tail = &before[before.len() - k..];
    (k..=now.len()).find(|&p| &now[p - k..p] == tail)
}

/// A pull request's link as the sheet may show it: `https://` only (`""` otherwise), so a link
/// can't run script.
/// A pull request's page as roll apps built it (from the service's source and the number), kept
/// to tell its repository (`pull_repo`): whole when it's one printable URL of at most 500
/// bytes. Shown as a link only when `https://` (the preview's view).
fn kept_url(url: &str) -> &str {
    if url.len() <= 500 && url.contains("://") && !url.chars().any(|c| c.is_whitespace() || c.is_control()) { url } else { "" }
}

/// What a previews route writes into roll code for its caller, named by roll code's own route
/// for it ([`Engine::grant_writes_code`], [`Engine::person_writes_code`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeWrite {
    /// A comment on the preview's change (asking a bot): `POST /v1/code/changes/{id}/comments`.
    Comment,
    /// A review on it (a resolved note is said there): `POST /v1/code/changes/{id}/reviews`.
    Review,
    /// A work item on its repo: `POST /v1/code/repos/{owner}/{repo}/work`.
    Work,
}

#[cfg(test)]
mod tests {
    /// A project's recordings hold at most one of the node's two shrink slots: a second project
    /// gets the other while the first holds one, and the first's next waits until its limit, then
    /// gives up (the photo is kept out, saying so).
    #[tokio::test]
    async fn a_second_project_gets_a_slot_while_the_first_holds_one_and_a_long_wait_gives_up() {
        let fair = super::Fair::new(super::SHRINKS_AT_ONCE, super::SHRINKS_A_PROJECT);
        let wait = std::time::Duration::from_millis(200);
        let held = fair.take("prj_a", wait).await.expect("the first project's first");
        // The node has a slot free, but not for the project holding one.
        let again = tokio::time::timeout(std::time::Duration::from_secs(5), fair.take("prj_a", wait)).await.expect("never waits past its limit");
        assert_eq!(again.err(), Some(super::NoSlot::Waited), "the first project's second waits, then gives up");
        let other = tokio::time::timeout(std::time::Duration::from_secs(5), fair.take("prj_b", wait)).await.expect("never waits past its limit");
        assert!(other.is_ok(), "another project gets the node's second slot");
        drop(held);
        assert!(fair.take("prj_a", wait).await.is_ok(), "free again once its first is done");
    }
}
