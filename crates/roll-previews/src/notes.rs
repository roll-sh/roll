//! Feedback left on a preview's pages (docs/previews.md, "Feedback on the preview page"), read
//! back from the change's reviews (or, on a preview of no change, from the preview's own notes,
//! kept in the same shape): the dashboard posts each note as a `comment` review whose body
//! starts "**Feedback on the preview** · `/path` · `selector`", then the note; a reply to one is a
//! `comment` review starting "**Reply on the preview** · `<the note's id>`", then the reply (Vercel
//! Comments' threads). This reads those shapes and nothing else, so ordinary reviews never show on
//! the page.

use serde::{Deserialize, Serialize};

/// How much of a note or a reply a `note` event carries ([`NoteEvent`]), in characters.
pub const EVENT_EXCERPT: usize = 280;

/// A `note` event's data, but for the note's own id (`GET /v1/previews/events`): a note or a
/// reply said on a preview, for automations, webhooks and roll MCP to follow (Vercel's comment
/// notifications). `outside` (a guest's, a reader's who can't push, or any on a fork's preview)
/// is what roll MCP's lockdown reads: then `note`, `path` and a guest's name are withheld.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteEvent {
    /// The note a reply answers (`None`: a note).
    pub reply_to: Option<String>,
    /// The page it's on (a reply: its note's, when known).
    pub path: Option<String>,
    pub branch: Option<String>,
    pub head: String,
    pub by: String,
    pub outside: bool,
    /// The note's or the reply's words, at most [`EVENT_EXCERPT`] characters, on one line.
    pub excerpt: String,
    /// The people it mentions: handles that name someone who can open the project's previews
    /// (`crate::Engine::mentions`), never one that names nobody.
    pub mentions: Vec<String>,
}

impl NoteEvent {
    /// The event of note or reply `body` by `by` on preview `r` (`None`: neither).
    pub fn of(r: &crate::store::Row, body: &str, by: &str, outside: bool, note_path: Option<&str>) -> Option<NoteEvent> {
        let (reply_to, path, words) = match (parse(body), parse_reply(body)) {
            (Some((path, _, note)), _) => (None, Some(path), note),
            (None, Some((to, reply))) => (Some(to), note_path.map(str::to_string), reply),
            (None, None) => return None,
        };
        let outside = outside || !r.trusted || by.starts_with("guest:");
        Some(NoteEvent { reply_to, path, branch: r.branch.clone(), head: r.head.clone(), by: by.to_string(), outside, excerpt: excerpt(&words), mentions: Vec::new() })
    }

    /// Its data with the note's (or the reply's) id.
    pub fn data(&self, id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "reply_to": self.reply_to,
            "path": self.path,
            "branch": self.branch,
            "head": self.head,
            "by": self.by,
            "outside": self.outside,
            "note": self.excerpt,
            "mentions": self.mentions,
        })
    }
}

/// How many people one note or reply may mention: its first ten `@handle`s; the rest stay text.
pub const MENTIONS_MAX: usize = 10;

/// The handles a note's or a reply's `words` name with `@`, the first [`MENTIONS_MAX`] different
/// ones in order: a roll handle's shape (letters, digits and `-`, at most 39), lowercased. An `@`
/// inside a word (`ada@example.com`) names nobody. Who they are isn't known here: a handle
/// counts only once roll's accounts say it's someone on the project (`crate::Engine::mentions`).
pub fn mentioned(words: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<char> = None;
    for (i, c) in words.char_indices() {
        let starts = c == '@' && !prev.is_some_and(|p| p.is_alphanumeric() || matches!(p, '_' | '-' | '.' | '@' | '/'));
        prev = Some(c);
        if !starts {
            continue;
        }
        let rest = &words[i + 1..];
        let len = rest.find(|x: char| !(x.is_ascii_alphanumeric() || x == '-')).unwrap_or(rest.len());
        let handle = rest[..len].trim_end_matches('-').to_ascii_lowercase();
        if handle.is_empty() || handle.starts_with('-') || len > 39 || out.contains(&handle) {
            continue;
        }
        out.push(handle);
        if out.len() == MENTIONS_MAX {
            break;
        }
    }
    out
}

/// `words` on one line, cut to [`EVENT_EXCERPT`] characters (an ellipsis said where it was cut).
fn excerpt(words: &str) -> String {
    let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= EVENT_EXCERPT {
        return line;
    }
    let mut cut: String = line.chars().take(EVENT_EXCERPT - 1).collect();
    cut.push('…');
    cut
}

/// A note on a page, as the page's feedback button lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Note {
    /// The review it was posted as: what resolving it dismisses.
    pub id: String,
    pub path: String,
    pub selector: String,
    pub note: String,
    /// Who left it (their handle).
    pub by: String,
    /// When, in milliseconds (a reply's too).
    pub at: i64,
    /// The replies to it, oldest first (the latest [`MAX_REPLIES`]).
    pub replies: Vec<Reply>,
    /// Whether a picture of its element is kept (`GET …/notes/{note}/crop`): a screenshot run
    /// cropped it from the page by its selector.
    pub crop: bool,
    /// How that picture was taken, when as the reviewer saw it ("390x844, after 2 steps").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop_as: Option<String>,
    /// The picture is the reviewer's own, of their tab, taken in their browser (Jam's, Marker.io's)
    /// and sent with the note, rather than roll's crop.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub crop_own: bool,
    /// How the reviewer saw the page, from the note itself: what roll's browser takes it as.
    #[serde(skip)]
    pub seen: Seen,
    /// Written by someone outside the team (a reader who can't push, a share link's guest): MCP's
    /// lockdown withholds its words, and roll's browser never takes its steps.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
    /// The work item it was made on its change's repo (`POST …/notes/{note}/work`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<NoteWork>,
    /// Whom it's assigned to (`PUT …/notes/{note}/assignment`): their roll handle, only while
    /// their own role in the project opens its previews ([`crate::Engine::assigned`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// How much it matters, as whoever set it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// roll recorded its author as one of its people ([`Comment::person`]): mail may reach them.
    #[serde(skip)]
    pub person: bool,
}

/// A note's priority (Linear's four): what its team said of it, nothing roll reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
}

impl Priority {
    pub const ALL: [Priority; 4] = [Priority::Urgent, Priority::High, Priority::Medium, Priority::Low];

    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Urgent => "urgent",
            Priority::High => "high",
            Priority::Medium => "medium",
            Priority::Low => "low",
        }
    }

    pub fn parse(s: &str) -> Option<Priority> {
        Priority::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// What of a preview waits on one person (`GET /v1/previews?for=me`, `Preview.waiting`): its
/// change asks them for a review of its head, and how many of its open notes are assigned to
/// them or mention them with no word of theirs after ([`Note::mentions_waiting`]). A note that is
/// both counts as assigned. `sign_off`: it asked them to sign off at its head, and they haven't.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub review: bool,
    pub assigned: u32,
    pub mentions: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sign_off: bool,
}

impl Waiting {
    pub fn any(&self) -> bool {
        self.review || self.assigned > 0 || self.mentions > 0 || self.sign_off
    }
}

impl Note {
    /// What was said in it, oldest first: the note, then its replies, each as (roll recorded its
    /// author as one of its people, roll code counts it outside the team, who, their words).
    fn said(&self) -> impl Iterator<Item = (bool, bool, &str, &str)> {
        std::iter::once((self.person, self.outside, self.by.as_str(), self.note.as_str())).chain(self.replies.iter().map(|r| (r.person, r.outside, r.by.as_str(), r.note.as_str())))
    }

    /// Who wrote words in it that name `handle` (lowercase) with `@` though roll code counts them
    /// outside the team (they can't push): [`Note::mentions_waiting`] asks whether each is the
    /// project's own. Never a guest, nor a name roll didn't record as one of its people's.
    pub fn outside_namers(&self, handle: &str) -> Vec<&str> {
        self.said().filter(|(person, outside, by, words)| *person && *outside && !by.starts_with("guest:") && mentioned(words).iter().any(|h| h == handle)).map(|(_, _, by, _)| by).collect()
    }

    /// Whether the note still waits on `handle` (lowercase) for a mention: its words or a reply's
    /// name them with `@`, and they've written nothing under it since the last that does. Whose
    /// words name someone is what decides it when they're written ([`crate::Engine::heard_review`]):
    /// someone roll recorded as one of its people who can push, or whom `team` says the project
    /// made one of its own though they can't (asked only of [`Note::outside_namers`]); never a
    /// guest's, a mirrored GitHub review's, or their own.
    pub fn mentions_waiting(&self, handle: &str, team: impl Fn(&str) -> bool) -> bool {
        let theirs = |by: &str| by.trim_start_matches('@').eq_ignore_ascii_case(handle);
        let mut waits = false;
        for (person, outside, by, words) in self.said() {
            if theirs(by) {
                waits = false;
            } else if person && !by.starts_with("guest:") && mentioned(words).iter().any(|h| h == handle) && (!outside || team(by)) {
                waits = true;
            }
        }
        waits
    }

    /// Nobody but its author has said anything under it yet: it waits for an answer.
    pub fn unanswered(&self) -> bool {
        self.replies.iter().all(|r| r.by == self.by)
    }
}

/// A preview's open notes as a list's row counts them (`GET /v1/previews`, `Preview.notes`):
/// how many nobody has resolved, and how many of those nobody has answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NoteCount {
    pub open: u32,
    pub unanswered: u32,
}

impl NoteCount {
    pub fn of(notes: &[Note]) -> NoteCount {
        NoteCount { open: notes.len() as u32, unanswered: notes.iter().filter(|n| n.unanswered()).count() as u32 }
    }
}

/// An open note among a project's (`GET /v1/previews/projects/{project}/notes`): the note, and
/// the preview and change it's on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProjectNote {
    #[serde(flatten)]
    pub note: Note,
    pub unanswered: bool,
    /// Its preview's id, title (a fork's is outside text, as the note then is), and what it
    /// previews.
    pub preview: String,
    pub title: String,
    /// Its change, or `None` on a preview of no change (a branch's, main's, a Git URL
    /// service's), which keeps its notes itself; then its branch.
    pub change: Option<String>,
    pub branch: Option<String>,
    pub repo: String,
    pub number: Option<i64>,
    pub github_pr: Option<i64>,
}

/// The most notes one page of a project's holds.
pub const PROJECT_NOTES_MAX: usize = 100;

/// Where a page of a project's notes ended (`next`, given back as `after`): the last note's time
/// and id, as `<at>.<id>`.
pub fn cursor(at: i64, id: &str) -> String {
    format!("{at}.{id}")
}

/// A cursor read back: `None` for anything [`cursor`] didn't write.
pub fn parse_cursor(s: &str) -> Option<(i64, String)> {
    let (at, id) = s.split_once('.')?;
    (crate::store::note_id_ok(id)).then_some(())?;
    Some((at.parse().ok()?, id.to_string()))
}

/// A note's work item: its number on the repo, and where the repo's work is shown.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NoteWork {
    pub number: u64,
    pub url: String,
}

/// How a note's reviewer saw its page (the note's own words, from the page's button): their
/// viewport, and the steps on that page roll's browser can take again: clicks (checking a box
/// is one), typing (as many `x`s as they typed: the button keeps how many characters, never
/// what), their choices in a list (by the option's place, never its words) and Enter or Escape,
/// after their last page change, the last 10.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub steps: Vec<crate::settings::Step>,
    /// Their browser's engine when it isn't Chromium's ([`crate::settings::BROWSERS`]): every
    /// browser on iOS is WebKit at a phone's size, Safari elsewhere WebKit, Firefox Firefox.
    pub browser: Option<String>,
}

impl Seen {
    /// Read from a note's body: its `<sub>` line's `390x844 viewport`, and "What they did".
    pub fn of(body: &str) -> Seen {
        let mut seen = Seen::default();
        if let Some(sub) = body.split("<sub>").nth(1).and_then(|s| s.split("</sub>").next()) {
            for part in sub.split(" · ") {
                // `Safari 18 on iOS`, `Firefox 133 on Windows` (the button's `browserOf`).
                if let Some((name, os)) = part.split_once(" on ")
                    && name.split_once(' ').is_some_and(|(_, v)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                {
                    seen.browser = if os == "iOS" {
                        Some("webkit-phone".into())
                    } else if name.starts_with("Safari ") {
                        Some("webkit".into())
                    } else if name.starts_with("Firefox ") {
                        Some("firefox".into())
                    } else {
                        None
                    };
                }
                if let Some((w, h)) = part.strip_suffix(" viewport").and_then(|v| v.split_once('x'))
                    && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
                    && (320..=2560).contains(&w)
                    && (320..=2000).contains(&h)
                {
                    (seen.width, seen.height) = (Some(w), Some(h));
                }
            }
        }
        // Roll's own part of the body (after the `<sub>` line): never the note's text.
        let Some(did) = body.split_once("</sub>").and_then(|(_, after)| after.split("What they did:").nth(1)) else { return seen };
        for line in did.lines().map(str::trim).take_while(|l| !l.starts_with("</details>")) {
            // `1. \`12s before · click button.pay\``
            let Some(what) = line.split_once(". `").and_then(|(_, rest)| rest.strip_suffix('`')).and_then(|s| s.split_once(" · ")).map(|(_, w)| w) else { continue };
            // Another page: what came before was done there.
            if what.starts_with("go to ") {
                seen.steps.clear();
                continue;
            }
            let step = if let Some(sel) = what.strip_prefix("click ").or_else(|| what.strip_prefix("check ")).or_else(|| what.strip_prefix("uncheck ")) {
                crate::settings::selector_ok(sel).then(|| crate::settings::Step::Click(sel.to_string()))
            } else if let Some((n, sel)) = what.strip_prefix("type ").and_then(|r| r.split_once(" characters in ")) {
                // Their length, never their words: the field sees as much typing as it did.
                n.parse::<usize>().ok().filter(|n| (1..=200).contains(n)).filter(|_| crate::settings::selector_ok(sel)).map(|n| crate::settings::Step::Type(sel.to_string(), "x".repeat(n)))
            } else if let Some((n, sel)) = what.strip_prefix("choose option ").and_then(|r| r.split_once(" in ")) {
                n.parse::<u32>().ok().filter(|n| (1..=crate::settings::MAX_OPTION).contains(n)).filter(|_| crate::settings::selector_ok(sel)).map(|n| crate::settings::Step::Choose(sel.to_string(), n))
            } else if let Some(rest) = what.strip_prefix("press ") {
                rest.split_once(" in ").map(|(k, _)| k).filter(|k| matches!(*k, "Enter" | "Escape")).map(|k| crate::settings::Step::Press(k.to_string()))
            } else {
                None
            };
            seen.steps.extend(step);
        }
        let over = seen.steps.len().saturating_sub(10);
        seen.steps.drain(..over);
        seen
    }

    /// What a crop taken this way says it is: the engine when not Chromium's, the viewport, and
    /// the steps taken first.
    pub fn label(&self) -> Option<String> {
        let (w, h) = (self.width?, self.height?);
        let engine = match self.browser.as_deref() {
            Some("webkit" | "webkit-phone") => "WebKit, ",
            Some("firefox") => "Firefox, ",
            _ => "",
        };
        Some(match self.steps.len() {
            0 => format!("{engine}{w}x{h}"),
            1 => format!("{engine}{w}x{h}, after 1 step"),
            n => format!("{engine}{w}x{h}, after {n} steps"),
        })
    }
}

/// A reply to a note: its own review.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reply {
    pub id: String,
    pub note: String,
    pub by: String,
    pub at: i64,
    /// Written by someone outside the team.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
    /// roll recorded its author as one of its people ([`Comment::person`]): mail may reach them.
    #[serde(skip)]
    pub person: bool,
}

pub const MAX_REPLIES: usize = 20;

/// Why a person is mailed (`note_tells.why`): what their own previews mail settings weigh when it
/// goes ([`NoteMail`] for a note or a reply, `preview_mail` for a failed preview).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A new note on their change, or on the branch they last pushed.
    Author,
    /// A reply to their note, its resolve, or a reply in a thread they wrote in or were named in.
    Thread,
    /// The note or the reply mentions them.
    Mention,
    /// Their push's preview failed (docs/previews.md, "Told when your push broke its preview"):
    /// their `preview_mail` decides it, never [`NoteMail`].
    Failed,
    /// A note was assigned to them (docs/previews.md, "Notes assigned, with a priority"): their
    /// `preview_mail` decides it too.
    Assigned,
    /// A change's preview asks them to sign off at a head (docs/previews.md, "A sign-off from the
    /// people you name"): their `preview_mail` decides it too.
    SignOff,
}

impl Why {
    /// Told to an account (`usr_…`) roll already matched, under their `preview_mail`; the others
    /// go to a handle, under their [`NoteMail`].
    pub fn by_account(self) -> bool {
        matches!(self, Why::Failed | Why::Assigned | Why::SignOff)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Why::Author => "author",
            Why::Thread => "thread",
            Why::Mention => "mention",
            Why::Failed => "failed",
            Why::Assigned => "assigned",
            Why::SignOff => "sign_off",
        }
    }

    /// A kept one's (an unknown word is a thread's: what every tell was before `why`).
    pub fn parse(s: &str) -> Why {
        match s {
            "author" => Why::Author,
            "mention" => Why::Mention,
            "failed" => Why::Failed,
            "assigned" => Why::Assigned,
            "sign_off" => Why::SignOff,
            _ => Why::Thread,
        }
    }
}

/// A person's own setting for previews' mail about notes (`GET`/`PUT /v1/previews/mail/me`,
/// docs/previews.md, "Your own mail"): it narrows what the project's `note_mail` sends them,
/// never widens it, in every project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteMail {
    /// Everything the project's `note_mail` sends.
    #[default]
    All,
    /// Only threads they're in and mentions: no new notes on their changes and branches.
    Threads,
    /// None.
    Off,
}

impl NoteMail {
    pub fn as_str(self) -> &'static str {
        match self {
            NoteMail::All => "all",
            NoteMail::Threads => "threads",
            NoteMail::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<NoteMail> {
        Some(match s {
            "all" => NoteMail::All,
            "threads" => NoteMail::Threads,
            "off" => NoteMail::Off,
            _ => return None,
        })
    }

    /// Whether mail told for `why` reaches them.
    pub fn wants(self, why: Why) -> bool {
        match self {
            // `preview_mail` decides these, not this.
            _ if why.by_account() => false,
            NoteMail::All => true,
            NoteMail::Threads => why != Why::Author,
            NoteMail::Off => false,
        }
    }
}

/// What a one-click unsubscribe link stops (each signs its own scope): one person's mail about
/// notes, or their `preview_mail` (their pushes' failed previews, notes assigned to them and
/// sign-offs asked of them), in
/// every project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsubscribe {
    Notes,
    Failed,
}

/// The reply a resolve leaves on the note (roll's Resolve, [`crate::Engine::resolve_note`]).
pub const RESOLVED: &str = "Resolved.";

/// Who resolves a note whose work item closed ([`crate::Engine::tend_fixed_notes`]): roll, no
/// person.
pub const ROLL: &str = "roll";

/// Notes an hour one share link's guests may leave.
pub const GUEST_PER_HOUR: usize = 10;

/// What a page may send roll to keep for its notes in an hour (a picture, a session replay, its
/// requests, a draft: each counts one), per visit of the team's and per share link for all of its
/// guests together: a note's worth of each for each of a share link's [`GUEST_PER_HOUR`] notes.
pub const UPLOADS_PER_HOUR: usize = 4 * GUEST_PER_HOUR;

/// What all of one preview's pages may send roll in an hour, every visit and share link together:
/// a visit is only the id its own cookie names, so a page that sends a new one each time gets a
/// new [`UPLOADS_PER_HOUR`], and this is what bounds what's kept for a preview's notes.
pub const PREVIEW_UPLOADS_PER_HOUR: usize = 5 * UPLOADS_PER_HOUR;

/// A note a guest sent from the page's button (`POST /__roll/notes`), as the page said it.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestNote {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub selector: String,
    pub note: String,
    #[serde(default)]
    pub viewport: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub requests: Vec<String>,
    /// The picture of their tab they took (`POST /__roll/screen`'s token), kept as the note's.
    #[serde(default)]
    pub screen: String,
    /// Their own requests through roll before the note (`POST /__roll/requests`'s token).
    #[serde(default)]
    pub through: String,
    /// Their session replay before the note (`POST /__roll/recording`'s token).
    #[serde(default)]
    pub recording: String,
}

/// The largest draft read from a page (`POST /__roll/draft`): a 4,000-character note is 12 KiB
/// in UTF-8 at most, and what happened on the page about as much again.
pub const DRAFT_MAX: usize = 64 << 10;
/// A note's length at most, as the page's form and roll's count it (UTF-16 units).
pub const NOTE_CHARS: usize = 4000;
/// The most drafts waiting for roll's window, per preview: the oldest go.
pub const DRAFTS_WAITING: usize = 20;

/// A note's draft as a team reviewer's page sent it (`POST /__roll/draft`), kept sealed on roll
/// until roll's window posts it: what the page's button used to put in that window's address.
/// All of it is the page's words (a fork's preview's code can send any), so roll's window reads
/// it as it read the address: text to show and to cut, never anything to follow.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub path: String,
    #[serde(default)]
    pub selector: String,
    /// The element's place on the page (`left,top,width,height`).
    #[serde(default, rename = "box")]
    pub place: String,
    #[serde(default)]
    pub viewport: String,
    pub note: String,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub requests: Vec<String>,
    /// The browser's user agent.
    #[serde(default)]
    pub ua: String,
}

impl Draft {
    /// A draft read from what a page sent, bounded: a note of 1 to [`NOTE_CHARS`] (one past it
    /// is refused, never cut: it's the reviewer's own words), and the page's own names and
    /// lines cut to what roll's window shows of them (5 errors and failed requests, 20 steps,
    /// 200 characters each).
    pub fn read(bytes: &[u8]) -> Result<Draft, String> {
        let mut d: Draft = serde_json::from_slice(bytes).map_err(|_| "expected {path, selector?, box?, viewport?, note, errors?, steps?, requests?, ua?}".to_string())?;
        d.note = d.note.trim().to_string();
        if d.note.is_empty() || d.note.encode_utf16().count() > NOTE_CHARS {
            return Err(format!("a note is 1 to {NOTE_CHARS} characters"));
        }
        let cut = |s: &mut String, n: usize| {
            if let Some((at, _)) = s.char_indices().nth(n) {
                s.truncate(at);
            }
        };
        let last = |l: &mut Vec<String>, most: usize| {
            let over = l.len().saturating_sub(most);
            l.drain(..over);
            l.iter_mut().for_each(|s| *s = page_line(s));
        };
        cut(&mut d.path, 2000);
        cut(&mut d.selector, 300);
        cut(&mut d.place, 64);
        cut(&mut d.viewport, 32);
        cut(&mut d.ua, 300);
        last(&mut d.errors, 5);
        last(&mut d.requests, 5);
        last(&mut d.steps, 20);
        Ok(d)
    }
}

/// A line of what went wrong on a page (an error, a request, a step), as a note and a replay's
/// timeline keep it: on one line, its runs of whitespace one space, cut to
/// [`PAGE_LINE_CHARS`] characters. The page's words: shown as text, never anything else.
pub fn page_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(PAGE_LINE_CHARS).collect()
}
pub const PAGE_LINE_CHARS: usize = 200;

/// The most of its reviewer's own requests through roll a note carries, newest first.
pub const NOTE_REQUESTS: usize = 50;
/// How far back they go from when the note's form opened (ms).
pub const NOTE_REQUESTS_MS: i64 = 120_000;

/// A request line as a note carries it: at most [`NOTE_REQUESTS`], and a method that isn't one
/// of HTTP's own said as `OTHER` (a method is the client's word, and a note's lines are read
/// where its words are).
pub fn note_requests(lines: impl IntoIterator<Item = crate::RequestLine>) -> Vec<crate::RequestLine> {
    lines.into_iter().take(NOTE_REQUESTS).map(request_line).collect()
}

/// A request line with a method that isn't one of HTTP's own said as `OTHER`.
pub fn request_line(mut l: crate::RequestLine) -> crate::RequestLine {
    if !matches!(l.method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS") {
        l.method = "OTHER".into();
    }
    l
}

/// The largest picture a reviewer may send of their own tab.
pub const SCREEN_MAX: usize = 1 << 20;
/// Its widest and tallest side (the page downscales to it).
pub const SCREEN_SIDE: u32 = 1600;

/// A reviewer's picture of their own tab, checked: at most [`SCREEN_MAX`] bytes, a PNG, JPEG or
/// WebP by its own bytes (whatever it was sent as), at most [`SCREEN_SIDE`] a side, and decoded
/// whole. Its type.
pub fn screen_ok(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() > SCREEN_MAX {
        return Err(format!("a picture is {} KiB at most", SCREEN_MAX >> 10));
    }
    let (format, mime) = match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => (image::ImageFormat::Png, "image/png"),
        Ok(image::ImageFormat::Jpeg) => (image::ImageFormat::Jpeg, "image/jpeg"),
        Ok(image::ImageFormat::WebP) => (image::ImageFormat::WebP, "image/webp"),
        _ => return Err("a picture is a PNG, JPEG or WebP".into()),
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SCREEN_SIDE);
    limits.max_image_height = Some(SCREEN_SIDE);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    match reader.decode() {
        Ok(img) if img.width() > 0 && img.height() > 0 => Ok(mime),
        Ok(_) => Err("the picture is empty".into()),
        Err(image::ImageError::Limits(_)) => Err(format!("a picture is {SCREEN_SIDE}x{SCREEN_SIDE} at most")),
        Err(_) => Err("the picture doesn't decode".into()),
    }
}

/// A guest's words made inert where a pull request shows them: no mention (`@` breaks), no
/// image, no HTML, no fence breaking out of a code span.
pub fn inert(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect::<String>()
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('@', "@\u{200b}")
        .replace("![", "!\u{200b}[")
        .replace("](", "]\u{200b}(")
}

/// One line for a code span: printable, no backtick, at most `n` characters.
fn span(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control() && *c != '`').take(n).collect()
}

/// A guest note's author (`guest:<name>`: no handle has a colon) and its review body, in the
/// dashboard's shape (`preview-feedback.tsx`'s `feedbackBody`), so roll reads it back as a
/// note. `url` is the preview's first service's; `label` the share link's.
pub fn guest_body(n: &GuestNote, url: &str, preview: &str, label: &str) -> Result<(String, String), String> {
    let name: String = n.name.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '\'')).take(40).collect::<String>().trim().to_string();
    if name.is_empty() {
        return Err("a guest's note needs their name".into());
    }
    let note = n.note.trim();
    if note.is_empty() || note.chars().count() > 4000 {
        return Err("a note is 1 to 4,000 characters".into());
    }
    let path: String = format!("/{}", n.path.trim_start_matches('/')).chars().filter(|c| !c.is_whitespace() && !"()<>[]`".contains(*c)).take(300).collect();
    let selector = span(&n.selector, 200);
    let place = if url.is_empty() { format!("`{path}`") } else { format!("[`{path}`]({}{path})", url.trim_end_matches('/')) };
    let viewport = Some(n.viewport.as_str()).filter(|v| v.split_once('x').is_some_and(|(w, h)| !w.is_empty() && !h.is_empty() && w.bytes().chain(h.bytes()).all(|b| b.is_ascii_digit())));
    let via = if label.trim().is_empty() { "a share link".to_string() } else { format!("the share link \"{}\"", span(label, 60)) };
    let meta: Vec<String> = [viewport.map(|v| format!("{v} viewport")), Some(format!("roll preview {preview}")), Some(format!("a guest, through {}", inert(&via)))].into_iter().flatten().collect();
    let mut body = format!("{}{place}{}\n\n{}\n\n<sub>{}</sub>", code_control::review::preview_note::HEAD, if selector.is_empty() { String::new() } else { format!(" · `{selector}`") }, inert(note), meta.join(" · "));
    let did: Vec<String> = n.steps.iter().take(20).enumerate().map(|(i, x)| format!("{}. `{}`", i + 1, span(x, 160))).collect();
    let lines: Vec<String> = n.errors.iter().take(5).map(|e| format!("- error: `{}`", span(e, 200))).chain(n.requests.iter().take(5).map(|r| format!("- `{}`", span(r, 200)))).collect();
    if !did.is_empty() || !lines.is_empty() {
        let summary: Vec<String> = [(did.len(), "step"), (n.errors.len().min(5), "error"), (n.requests.len().min(5), "failed request")]
            .into_iter()
            .filter(|(k, _)| *k > 0)
            .map(|(k, w)| format!("{k} {w}{}", if k == 1 { "" } else { "s" }))
            .collect();
        let parts: Vec<String> = [if did.is_empty() { String::new() } else { format!("What they did:\n\n{}", did.join("\n")) }, lines.join("\n")].into_iter().filter(|p| !p.is_empty()).collect();
        body = format!("{body}\n\n<details><summary>On the page: {}</summary>\n\n{}\n\n</details>", summary.join(", "), parts.join("\n\n"));
    }
    Ok((format!("guest:{name}"), body))
}

/// The bodies' shapes are roll code's (chat ops carries notes to Slack and back too).
pub use code_control::review::preview_note::{parse, parse_reply};

/// A change's comment review, as notes are read from it.
pub struct Comment {
    pub id: String,
    pub body: String,
    pub by: String,
    pub at: i64,
    /// Its author can't push to the repo (the review's own mark), or it's a share link's guest's.
    pub outside: bool,
    /// roll recorded `by` as one of its people's handles: a review a person made in roll, or a
    /// note a signed-in person said in roll. Never a GitHub login (a mirrored review's), an agent's
    /// or an app's name, a guest or the operator: a name that only looks like a handle is mailed
    /// nothing and mentions nobody.
    pub person: bool,
}

/// The notes in a change's comment reviews, each with its replies (a reply to anything else
/// is dropped), in the reviews' order.
pub fn thread(comments: impl IntoIterator<Item = Comment>) -> Vec<Note> {
    let mut notes: Vec<Note> = Vec::new();
    let mut replies: Vec<(String, Reply)> = Vec::new();
    for c in comments {
        if let Some((path, selector, note)) = parse(&c.body) {
            let outside = c.outside || c.by.starts_with("guest:");
            // Its steps aren't taken from outside the team (a reader's could click anything).
            let seen = if outside { Seen { steps: Vec::new(), ..Seen::of(&c.body) } } else { Seen::of(&c.body) };
            notes.push(Note { id: c.id, path, selector, note, by: c.by, at: c.at, replies: Vec::new(), crop: false, crop_as: None, crop_own: false, seen, outside, work: None, assignee: None, priority: None, person: c.person });
        } else if let Some((to, note)) = parse_reply(&c.body) {
            let outside = c.outside || c.by.starts_with("guest:");
            replies.push((to, Reply { id: c.id, note, by: c.by, at: c.at, outside, person: c.person }));
        }
    }
    replies.sort_by_key(|(_, r)| r.at);
    for n in &mut notes {
        n.replies = replies.iter().filter(|(to, _)| *to == n.id).map(|(_, r)| r.clone()).collect();
        let over = n.replies.len().saturating_sub(MAX_REPLIES);
        n.replies.drain(..over);
    }
    notes
}

#[cfg(test)]
mod tests {
    #[test]
    fn mentions_are_handles_after_an_at_the_first_ten_once_each() {
        assert_eq!(super::mentioned("@Ada, can you and @bob-2- look? Not ada@example.com nor @ alone, @ada again"), ["ada", "bob-2"]);
        assert!(super::mentioned(&format!("@{}", "a".repeat(40))).is_empty(), "longer than any handle");
        let many: String = (0..12).map(|i| format!("@p{i} ")).collect();
        assert_eq!(super::mentioned(&many).len(), super::MENTIONS_MAX);
    }
}
