//! A note's session replay (docs/previews.md, "Feedback on the preview page"): what its reviewer's
//! page looked like and what they did on it in about the minute before the note, as the page's
//! own recorder (`recorder.js`) kept it: one full snapshot of the DOM, then its mutations,
//! scrolls, pointer moves, clicks and viewport changes. An open shadow root is a node of its own
//! under its host (`r`), and a same-origin frame's document under its `<iframe>` (`d`), what's in
//! each under it, cleaned as the rest is. A canvas's pixels are a small picture of them
//! (`{k: "canvas"}`): a `data:` PNG, JPEG or WebP, bounded each and in all.
//!
//! The recorder masks what a person typed before anything leaves their browser. This reads what
//! it sent as untrusted data all the same (a page's code shares the recorder's realm, and a
//! fork's preview's code is a stranger's): parsed by shape, bounded by the bytes present, masked
//! again by the same rules, and with everything active left out, before it's kept: its CSS too
//! ([`css`]), which the recorder inlines so a replay loads no stylesheet, with the fonts it
//! could read from other hosts. The pictures and fonts it shows from the preview's own hosts
//! are listed here and kept by roll, once a preview each ([`assets`]). The player
//! (`apps/dashboard/src/lib/preview-recording.ts`) trusts neither.

pub mod assets;
mod css;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// The largest recording a page may send.
pub const MAX: usize = 2 << 20;
/// The most events in one, and the most nodes its snapshot and mutations name in all.
pub const MAX_EVENTS: usize = 20_000;
pub const MAX_NODES: usize = 100_000;
/// The longest attribute value kept (an inline image's `data:` URL is longer: dropped).
const MAX_ATTR: usize = 16 << 10;
/// The most shadow roots (and frames' documents: a root too) kept one inside another, and in all
/// from a snapshot on (with the mutations after it): past either, a root is left out with
/// everything in it.
const MAX_SHADOW_DEPTH: u8 = 16;
const MAX_SHADOWS: usize = 2_000;
/// The most pictures of its page's own a recording lists for roll to serve its player
/// ([`Recording::pictures`]), and the longest URL of one.
pub const MAX_PICTURES: usize = 64;
const PICTURE_URL_MAX: usize = 2 << 10;
/// A sheet many shadow roots adopt has its text in one `<style>`; the others are empty and name it
/// (`data-roll-same`), and the player copies the text into each. The most of those from a snapshot
/// on, and the most bytes they copy in all (each copy at its sheet's size then, and again at each
/// later change of the sheet's): past either, a copy is a plain empty `<style>`, and a change that
/// would pass it isn't kept.
const MAX_SAME: usize = 10_000;
const MAX_COPIED: usize = 32 << 20;
/// A canvas's picture: the most bytes of one (its `data:` URL), and the most pictures and bytes
/// of them in a recording. Past either, a picture is left out (the canvas plays its last one).
const CANVAS_FRAME_MAX: usize = 64 << 10;
const MAX_CANVAS_FRAMES: usize = 300;
const MAX_CANVAS_BYTES: usize = 512 << 10;
/// The most notes whose recording is kept, per preview: the oldest go.
pub const KEPT: usize = 20;
/// The most recordings waiting for their notes, per preview and owner (the team, or one share
/// link's guests): the oldest go.
pub const WAITING: usize = 5;
/// Sessions kept without a note (docs/previews.md, "Sessions kept without a note"): the most a
/// preview keeps, the most of them only sampled (nothing went wrong in them), and the most sealed
/// bytes of them a project keeps across its previews. Past any, the oldest go (sampled ones first).
pub const SESSIONS_KEPT: usize = 50;
pub const SAMPLED_KEPT: usize = 5;
pub const PROJECT_SESSION_BYTES: usize = 64 << 20;
/// A replay's timeline (docs/previews.md, "A kept session's errors and requests"): the most of
/// its page's errors a recording keeps (the last ones), each a line as a note's is
/// ([`crate::notes::page_line`]); the most of its console's lines (`console.error` and
/// `console.warn`, the last ones), each such a line too; the most of its page changes; the most
/// requests roll adds to a kept session (its visitor's every one through roll in the time it
/// covers: as many as roll's proxy keeps, [`crate::runtime::REQUESTS_KEPT`]), and the most bytes
/// they add. A request is a failed or slow one when it failed (400 or more) or took [`SLOW_MS`]
/// or longer: those are kept first when they don't all fit.
pub const LOG_ERRORS: usize = 20;
pub const LOG_CONSOLE: usize = 50;
pub const LOG_NAVS: usize = 50;
pub const LOG_REQUESTS: usize = crate::runtime::REQUESTS_KEPT;
pub const LOG_BYTES: usize = 48 << 10;
pub const SLOW_MS: u64 = 1000;
/// The requests the page's browser timed (docs/previews.md, "Its visitor's requests, as a
/// waterfall": Resource Timing, every host's), the page's word: the most a recording keeps (the
/// newest), the most bytes of them, the longest one (ms; longer is said as this), and the largest
/// transfer size believed (bytes; larger is said as none). Past the count or the bytes the oldest
/// go, and the recording says how many went ([`Recording::res_dropped`]).
pub const LOG_RESOURCES: usize = 300;
pub const RESOURCE_BYTES: usize = 64 << 10;
const RESOURCE_MS_MAX: u64 = 10 * 60_000;
const RESOURCE_SIZE_MAX: u64 = 1 << 40;
/// The longest origin of another host's request kept (`https://` and a whole host name and port).
const ORIGIN_MAX: usize = 280;
/// How far apart (ms) a request the browser timed without roll's id of it (an older recorder's) and
/// roll's proxy line of it may be and still be one request: the proxy's times are placed on the
/// recording's clock from when its upload came ([`session_log`]), which the upload's own trip puts
/// out. A request the browser names by its line's id joins it whatever their times.
pub const JOIN_SLACK_MS: u64 = 500;
/// A proxy line's id as its answer's `Server-Timing` says it (`roll;desc="<id>"`, runtime.rs
/// `timed_by_roll`): this many lowercase hex digits. Anything else a page says isn't one.
pub const LINE_ID_LEN: usize = 16;
/// What made a request, as the browser says it (`initiatorType`, or `navigation`): anything else
/// is `other`.
const RESOURCE_KINDS: [&str; 15] = ["navigation", "fetch", "xmlhttprequest", "beacon", "script", "link", "css", "img", "image", "iframe", "frame", "video", "audio", "track", "other"];
/// What a kept session's summary says a person did (its `did`, [`LogSummary`]): at most this many
/// distinct selectors clicked, pages visited and statuses answered (past it, the half done first
/// and the half done last), and request paths for search.
pub const DID_CLICKS: usize = 32;
pub const DID_VISITS: usize = 16;
pub const DID_STATUSES: usize = 16;
pub const SUMMARY_PATHS: usize = 50;
/// The most of a kept session's console lines its summary holds for a search (`q`): each once,
/// the newest first kept (the ones nearest what went wrong), at most [`LOG_CONSOLE`] of them and
/// this many bytes. The summary is sealed beside the recording and counted in its `stored`
/// bytes, so these count toward the project's [`PROJECT_SESSION_BYTES`] as the recording does.
pub const SUMMARY_CONSOLE_BYTES: usize = 8 << 10;
/// The most steps a funnel of what people did has (`did`, then up to four `then`s). Each step is
/// read from the same summary, which keeps only the first and last time of each thing
/// ([`Did`]), so a step is placed at a time the summary can prove: the further a funnel goes, the
/// likelier a session that did it in order is missed (never one listed that didn't). Five is
/// PostHog's usual funnel and keeps an address short and a page's cost a few comparisons a session.
pub const FUNNEL_STEPS: usize = 5;

/// Why a page sent a session (`?why=`), as the page says (its code shares the recorder's realm):
/// the words roll knows, each once, in this order; none of them is a sample. Never what bounds
/// what's kept: the caps above do.
pub fn reasons(why: &str) -> Vec<&'static str> {
    const KNOWN: [&str; 3] = ["error", "request", "rage"];
    KNOWN.into_iter().filter(|k| why.split(',').any(|w| w == *k)).collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    v: u8,
    /// The page's path when the note was left (never its query).
    #[serde(default)]
    path: String,
    /// The note's moment, on the events' clock (ms).
    at: u64,
    events: Vec<Event>,
    /// The pictures it shows from its page's own origin, outside a masked region, as roll lists
    /// them when it keeps it ([`clean`] makes the list whatever the page sent: never the page's to
    /// say): what roll serves its player (`GET …/notes/{note}/recording/pictures/{n}`), by their
    /// place here, so a private preview's replay shows them. Read back as kept ([`for_note`],
    /// [`session_log`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pictures: Vec<String>,
    /// The largest size each of its `pictures` was shown at, in CSS pixels (`[w, h]`, by place):
    /// an `<img>`'s box as the recorder measured it (`data-roll-box`), else the largest viewport
    /// it has (a CSS background's, a `<source>`'s), each way within [`assets::SHOWN_MAX`]. roll's
    /// own, made with the list: what a photo past [`assets::PICTURE_MAX`] is shrunk to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shown: Vec<[u32; 2]>,
    /// The fonts its `@font-face` rules load by URL: from the preview's own hosts (its page's
    /// origin and its other services'), and another site's by `https:` (one past the recorder's
    /// `data:` budget, or one the visitor's browser couldn't read), listed and served as its
    /// pictures are (`GET …/notes/{note}/recording/fonts/{n}`), [`assets::MAX_FONTS`] at most.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fonts: Vec<String>,
    /// How many of the requests its browser timed weren't kept: the recorder's caps (the oldest of
    /// a segment's past its 150 or 32 KiB) and roll's ([`LOG_RESOURCES`], [`RESOURCE_BYTES`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    res_dropped: u32,
}

/// A request's phases as its browser timed them, each `[from, ms]` after its start: redirect,
/// DNS, connect, TLS, request to first byte, download (a phase it didn't have is `[0, 0]`).
type Phases = [[u64; 2]; 6];

/// The keys a recording names for a flow to press (`{k: "key"}`).
pub const FLOW_KEYS: [&str; 3] = ["Enter", "Escape", "Tab"];

/// A stable selector as the recorder names an element (`recorder.js`'s `selectorOf`), and the only
/// kind a recording keeps: 200 bytes at most, 1 to 8 steps joined by ` > `, each `#id`,
/// `[data-testid="…"]`, `[data-test="…"]`, `tag[name="…"]`, `tag` or `tag:nth-of-type(n)`. No
/// other attribute, so it carries nothing of what a person typed, only the page's own markup.
pub fn selector_ok(sel: &str) -> bool {
    let ident = |s: &str, first_alpha: bool| !s.is_empty() && s.len() <= 80 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') && (!first_alpha || s.as_bytes()[0].is_ascii_alphabetic());
    let quoted = |s: &str| s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).is_some_and(|v| !v.is_empty() && v.len() <= 80 && v.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'"' && b != b'\\'));
    let tag = |s: &str| !s.is_empty() && s.len() <= 40 && s.as_bytes()[0].is_ascii_lowercase() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let step = |p: &str| {
        if let Some(id) = p.strip_prefix('#') {
            return ident(id, true);
        }
        if let Some(rest) = p.strip_prefix("[data-testid=").or_else(|| p.strip_prefix("[data-test=")) {
            return rest.strip_suffix(']').is_some_and(quoted);
        }
        if let Some((t, rest)) = p.split_once("[name=") {
            return tag(t) && rest.strip_suffix(']').is_some_and(quoted);
        }
        match p.split_once(":nth-of-type(") {
            Some((t, n)) => tag(t) && n.strip_suffix(')').filter(|d| !d.starts_with('0')).and_then(|d| d.parse::<u32>().ok()).is_some_and(|n| (1..=10_000).contains(&n)),
            None => tag(p),
        }
    };
    let steps: Vec<&str> = sel.split(" > ").collect();
    !sel.is_empty() && sel.len() <= 200 && steps.len() <= 8 && steps.iter().all(|p| step(p))
}

/// A kept recording's pictures and fonts, read without the rest of it.
#[derive(Deserialize)]
pub struct Assets {
    #[serde(default)]
    pub pictures: Vec<String>,
    #[serde(default)]
    pub shown: Vec<[u32; 2]>,
    #[serde(default)]
    pub fonts: Vec<String>,
}

impl Assets {
    /// The `n`th URL of `kind`'s list.
    pub fn nth(&self, kind: assets::Kind, n: usize) -> Option<&str> {
        match kind {
            assets::Kind::Picture => self.pictures.get(n),
            assets::Kind::Font => self.fonts.get(n),
        }
        .map(String::as_str)
    }

    /// The largest CSS size the `n`th picture was shown at (`None`: a recording kept before roll
    /// said), within [`assets::SHOWN_MAX`] each way whatever the recording says.
    pub fn shown(&self, n: usize) -> Option<(u32, u32)> {
        self.shown.get(n).map(|[w, h]| ((*w).clamp(1, assets::SHOWN_MAX), (*h).clamp(1, assets::SHOWN_MAX)))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
enum Event {
    /// The whole document: its viewport, where it's scrolled to, and every node in document
    /// order (a parent before its children).
    Snap { t: u64, w: u32, h: u32, x: i32, y: i32, nodes: Vec<Node> },
    /// What changed: nodes gone, nodes added (each before `b`, or last), attributes set or
    /// removed, text changed.
    Mut {
        t: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rm: Vec<u32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add: Vec<Node>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attr: Vec<(u32, String, Option<String>)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        text: Vec<(u32, String)>,
    },
    /// An element scrolled (`id` 0: the window).
    Scroll { t: u64, id: u32, x: i32, y: i32 },
    Move { t: u64, x: i32, y: i32 },
    /// A click; `sel`: the clicked element's stable selector, when the recorder could name it
    /// ([`selector_ok`]), what a flow replays.
    Click {
        t: u64,
        x: i32,
        y: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sel: Option<String>,
    },
    /// Typing into the field `sel` names: never what was typed. `pw`: a password field (`sel`
    /// empty when the recorder couldn't name it: a flow still ends there).
    Input {
        t: u64,
        sel: String,
        #[serde(default, skip_serializing_if = "is_zero")]
        pw: u32,
    },
    /// A key a flow replays (`FLOW_KEYS`) on the element `sel` names.
    Key { t: u64, sel: String, key: String },
    Size { t: u64, w: u32, h: u32 },
    /// What canvas `id` draws, from then on: a small `data:` picture of it.
    Canvas { t: u64, id: u32, d: String },
    /// An uncaught error or a rejected promise on the page (`m`: its message, the page's words),
    /// as the recorder heard it.
    Error { t: u64, m: String },
    /// A `console.error` or `console.warn` the page made (`l`: `error` or `warn`; `m`: its
    /// arguments as one line, the page's words), heard where its sessions are kept. Only a kept
    /// session keeps them, masked ([`session_log`]); a note's recording doesn't ([`for_note`]).
    Console { t: u64, l: String, m: String },
    /// The page's address changed to `path` (never its query), or a segment started on it.
    Nav { t: u64, path: String },
    /// A request of the visitor's that roll's proxy answered (`t`: when it was sent): roll's own
    /// word, added as a session is kept ([`session_log`]). One a page sends is dropped. Where the
    /// browser timed it too, its `t` and `ms` are the browser's, with what the browser said of it
    /// (`i`, `z`, `p`: a [`Event::Res`]'s), so it shows once.
    Req {
        t: u64,
        method: String,
        path: String,
        status: u16,
        ms: u64,
        /// The preview's other service that answered it (a page on `web` calling `api`); none for
        /// the page's own.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        sv: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        i: String,
        #[serde(default, skip_serializing_if = "is_zero64")]
        z: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        p: Option<Phases>,
    },
    /// A request the page made as its browser timed it (Resource Timing): `t` when it started and
    /// `ms` how long it took, on the recording's clock; `u` its own origin's path, or another
    /// host's origin and path (never a query); `i` what made it ([`RESOURCE_KINDS`]); `s` its
    /// status and `z` its transfer size, where the browser said; `p` its phases where the browser
    /// gave them (another host's without `Timing-Allow-Origin` has none); `r` the id of roll's
    /// line of it, as its answer's `Server-Timing` said ([`LINE_ID_LEN`]: only until it's joined);
    /// `sv` the preview's other service it went to, said by roll as it keeps the session (its `u`
    /// then that service's path). The page's word, cleaned ([`clean`]), masked and joined to
    /// roll's line of it where there is one ([`session_log`]).
    Res {
        t: u64,
        ms: u64,
        u: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        r: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        sv: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        i: String,
        #[serde(default, skip_serializing_if = "is_zero16")]
        s: u16,
        #[serde(default, skip_serializing_if = "is_zero64")]
        z: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        p: Option<Phases>,
    },
    /// One of a flow's steps starting (`n`: its place in the flow's steps, 1 on, checkpoints
    /// counted), in a failed flow's run's recording: roll's word, from the flows' run that
    /// replayed it ([`flow_run`]), never the page's (one a page sends is dropped). `why`: what
    /// stopped the flow there, on the step it failed at.
    Step {
        t: u64,
        n: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        why: String,
    },
}

/// An element (`n`, with its attributes) or a text node (`x`), under `p` (0: the document).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    i: u32,
    p: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    b: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    n: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    a: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<String>,
    /// An SVG element.
    #[serde(default, skip_serializing_if = "is_zero")]
    s: u32,
    /// Its parent's shadow root (nothing of its own: no `n`, `a` or `x`).
    #[serde(default, skip_serializing_if = "is_zero")]
    r: u32,
    /// Its parent `<iframe>`'s document (nothing of its own either).
    #[serde(default, skip_serializing_if = "is_zero")]
    d: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_zero16(n: &u16) -> bool {
    *n == 0
}

fn is_zero64(n: &u64) -> bool {
    *n == 0
}

/// What's known of a node the recording named, for what comes after it.
#[derive(Clone, Copy, Default)]
struct Known {
    /// A text node.
    text: bool,
    /// Text under it is masked: a field's, an editable region's, `[data-roll-mask]`'s.
    masked: bool,
    /// CSS (a `<style>`'s text): never masked.
    css: bool,
    field: Field,
    /// A shadow root, or a frame's document.
    root: bool,
    /// How many shadow roots and frames' documents it's in (a root counts itself).
    depth: u8,
    /// An `<iframe>`, and a `<canvas>`.
    frame: bool,
    canvas: bool,
    /// An element that shows a picture by its URL (`<img>`, `<source>`, `<input type=image>`,
    /// SVG's `<image>`).
    picture: bool,
    /// A text node's parent.
    of: u32,
    /// A text node's length; a `<style>`'s text's in all.
    len: usize,
    /// A `<style>` that names another for its text (`data-roll-same`).
    same: bool,
    /// How many `<style>`s name this one.
    copies: usize,
}

/// What's been kept from a snapshot on, against the recording's caps.
#[derive(Default)]
struct Kept {
    shadows: usize,
    same: usize,
    copied: usize,
}

/// A canvas's picture as kept: a `data:` PNG, JPEG or WebP in base64, nothing else in it, of
/// [`CANVAS_FRAME_MAX`] at most.
fn canvas_picture_ok(d: &str) -> bool {
    let Some(b64) = ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/webp;base64,"].iter().find_map(|p| d.strip_prefix(p)) else { return false };
    let body = b64.trim_end_matches('=');
    d.len() <= CANVAS_FRAME_MAX && b64.len() - body.len() <= 2 && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// `text` (`len` bytes) going under CSS node `parent` (or replacing `was` bytes there), counted
/// against what's copied of it: false when that passes [`MAX_COPIED`].
fn copy_text(known: &mut HashMap<u32, Known>, kept: &mut Kept, parent: u32, len: usize, was: usize) -> bool {
    let Some(p) = known.get_mut(&parent) else { return true };
    let copied = kept.copied + p.copies * len;
    if copied > MAX_COPIED {
        return false;
    }
    kept.copied = copied;
    p.len = p.len + len - was.min(p.len);
    true
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Field {
    #[default]
    None,
    /// An `<input>` a person types in or chooses with: its value is never kept as it is.
    Input,
    /// An `<input type=button|submit|reset>`: its value is the page's own label.
    Button,
    /// An `<input type=password>`, now or ever: nothing of its value is kept, not its length.
    Password,
    Textarea,
}

/// A value a person typed, as a recording keeps it: as many dots, 64 at most.
fn dots(value: &str) -> String {
    "•".repeat(value.chars().count().min(64))
}

/// Text a person may have typed (or the page marked `data-roll-mask`): its shape, not its words.
fn mask(text: &str) -> String {
    text.chars().map(|c| if c.is_whitespace() { c } else { '•' }).collect()
}

/// `value` is a URL that runs something (`javascript:`, however it's spaced or cased).
fn runs(value: &str) -> bool {
    let v: String = value.chars().filter(|c| !c.is_whitespace() && !c.is_control()).take(16).collect::<String>().to_ascii_lowercase();
    v.starts_with("javascript:") || v.starts_with("vbscript:") || v.starts_with("data:text/html")
}

fn name_ok(name: &str, most: usize) -> bool {
    !name.is_empty() && name.len() <= most && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b)) && !name.as_bytes()[0].is_ascii_digit()
}

fn field_of(tag: &str, attrs: &BTreeMap<String, String>) -> Field {
    match tag {
        "textarea" => Field::Textarea,
        "input" => match attrs.get("type").map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("password") => Field::Password,
            Some("button" | "submit" | "reset") => Field::Button,
            _ => Field::Input,
        },
        _ => Field::None,
    }
}

/// An attribute as it's kept: `None` leaves it out (an event handler, a URL that runs something,
/// a password's value, one too long), a typed value is dots, and what a masked region says of
/// itself (its `alt`, `title`…) is masked with its text.
fn attr(name: &str, value: &str, of: &Known) -> Option<String> {
    let name = name.to_ascii_lowercase();
    if !name_ok(&name, 64) || name.starts_with("on") || name == "srcdoc" || value.len() > MAX_ATTR || runs(value) {
        return None;
    }
    if name == "style" {
        return Some(css::inline(value, of.masked));
    }
    if name == "value" {
        return match of.field {
            Field::Password => None,
            Field::Input | Field::Textarea => Some(dots(value)), // mask: a typed value
            Field::Button | Field::None => Some(value.to_string()),
        };
    }
    if of.masked && !of.text {
        return match name.as_str() {
            "alt" | "title" | "aria-label" | "placeholder" | "label" => Some(mask(value)),
            "src" | "srcset" | "poster" | "data" | "href" | "xlink:href" => None,
            _ => Some(value.to_string()),
        };
    }
    Some(value.to_string())
}

/// A text node's text as it's kept, by what it's under: CSS cleaned (its fonts by URL only from
/// `hosts`), a masked region's masked.
fn text_of(under: &Known, text: &str, hosts: &[String]) -> String {
    if under.css {
        css::sheet(text, hosts)
    } else if under.masked {
        mask(text)
    } else {
        text.to_string()
    }
}

/// Whether an element masks itself and everything in it: an editable region, a field a person
/// types in or chooses from, `[data-roll-mask]`.
fn masks(tag: &str, a: &BTreeMap<String, String>) -> bool {
    a.get("contenteditable").is_some_and(|v| !v.trim().eq_ignore_ascii_case("false")) || a.contains_key("data-roll-mask") || matches!(tag, "textarea" | "select")
}

/// The copies that name `id`: the player's follow the id, whatever's added under it again.
fn copies_of(known: &HashMap<u32, Known>, id: u32) -> usize {
    known.get(&id).map_or(0, |k| k.copies)
}

/// Reads one node in: what's kept of it (`None`: left out, with everything under it). `hosts`:
/// the preview's origins, the only ones a `<style>` keeps a font from by URL.
fn node(mut n: Node, known: &mut HashMap<u32, Known>, kept: &mut Kept, hosts: &[String]) -> Option<Node> {
    // The document itself has no state; any other parent must be an element or a shadow root
    // that was kept.
    let parent = if n.p == 0 { Known::default() } else { known.get(&n.p).copied().filter(|p| !p.text)? };
    if n.i == 0 {
        return None;
    }
    if n.r != 0 || n.d != 0 {
        // A shadow root: an element's (not a `<style>`'s or a field's); a frame's document: an
        // `<iframe>`'s. Nothing of its own, and not past the depth or the count. What's in it is
        // read as the rest is, masked as its host.
        let host_ok = if n.d != 0 { n.d == 1 && n.r == 0 && parent.frame } else { n.r == 1 && !parent.css && parent.field == Field::None };
        if !host_ok || n.p == 0 || parent.root || n.n.is_some() || n.x.is_some() || parent.depth >= MAX_SHADOW_DEPTH || kept.shadows >= MAX_SHADOWS {
            return None;
        }
        kept.shadows += 1;
        known.insert(n.i, Known { masked: parent.masked, root: true, depth: parent.depth + 1, copies: copies_of(known, n.i), ..Known::default() });
        return Some(Node { b: 0, a: BTreeMap::new(), s: 0, ..n });
    }
    // An SVG element's name and its attributes' keep their case (`linearGradient`, `viewBox`);
    // an HTML element's are lowercase, as what's checked by is.
    let Some(tag) = n.n.as_deref().map(str::to_ascii_lowercase) else {
        // Text: a field's own (a textarea's default value) is its value, kept as the element's.
        let text = n.x.take()?;
        if parent.field == Field::Textarea {
            return None;
        }
        let text = text_of(&parent, &text, hosts);
        if parent.css && !copy_text(known, kept, n.p, text.len(), 0) {
            return None;
        }
        known.insert(n.i, Known { text: true, masked: parent.masked, css: parent.css, depth: parent.depth, of: n.p, len: text.len(), copies: copies_of(known, n.i), ..Known::default() });
        return Some(Node { x: Some(text), a: BTreeMap::new(), s: 0, ..n });
    };
    // A `<style>` holds only text: what an element under it holds is no stylesheet (a `<style>`
    // applies its own text only), so it's never cleaned as one, and a copy's `textContent` would
    // make it one.
    if parent.css {
        return None;
    }
    // Nothing that runs, nor what only shows where nothing runs; never roll's own toolbar. No
    // link: a replay loads no stylesheet (the recorder inlines them) and nothing else a link names.
    let svg = n.s == 1;
    if !svg {
        n.a = std::mem::take(&mut n.a).into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
    }
    if !name_ok(&tag, 64) || matches!(tag.as_str(), "script" | "noscript" | "link") || n.a.contains_key("data-roll-feedback") {
        return None;
    }
    // A `<style>` copying another's text names a `<style>` already kept that has its own, within
    // the caps; any other `data-roll-same` is left out.
    let same = n.a.remove("data-roll-same").filter(|_| tag == "style").and_then(|v| {
        let of = v.parse::<u32>().ok().filter(|&id| id != n.i)?;
        let h = known.get_mut(&of).filter(|h| h.css && !h.text && !h.same)?;
        let copied = kept.copied + h.len;
        if kept.same >= MAX_SAME || copied > MAX_COPIED {
            return None;
        }
        h.copies += 1;
        kept.same += 1;
        kept.copied = copied;
        Some(of.to_string())
    });
    let me = Known {
        masked: parent.masked || masks(&tag, &n.a),
        css: tag == "style",
        field: field_of(&tag, &n.a),
        depth: parent.depth,
        picture: matches!(tag.as_str(), "img" | "source" | "input" | "image"),
        frame: tag == "iframe" && !svg,
        canvas: tag == "canvas" && !svg,
        same: same.is_some(),
        copies: copies_of(known, n.i),
        ..Known::default()
    };
    known.insert(n.i, me);
    let mut a: BTreeMap<String, String> = std::mem::take(&mut n.a).into_iter().filter_map(|(k, v)| attr(&k, &v, &me).map(|v| (k, v))).collect();
    if let Some(of) = same {
        a.insert("data-roll-same".into(), of);
    }
    let name = if svg { n.n.take().unwrap_or(tag) } else { tag };
    Some(Node { n: Some(name), a, x: None, ..n })
}

/// The pictures a recording shows from `origin` (its page's own), in the order it shows them:
/// URLs as the player resolves them (against the page's address), without a fragment, never
/// roll's own `/__roll/` paths, [`MAX_PICTURES`] at most. Read from what [`clean`] keeps, so
/// nothing a masked region held is ever one.
struct Listed {
    origin: String,
    base: Option<url::Url>,
    list: Vec<String>,
    /// The largest box each of `list` was shown in (an `<img>`'s), by place: `None` until one
    /// was measured.
    boxes: Vec<Option<(u32, u32)>>,
    /// The largest viewport the recording had: the size of a picture with no box of its own.
    viewport: (u32, u32),
    /// The preview's origins (the page's first): where a font is listed from by any URL (another
    /// site's only by `https:`).
    hosts: Vec<String>,
    fonts: Vec<String>,
}

impl Listed {
    fn new(origin: Option<&str>, others: &[String], path: &str) -> Listed {
        let origin = origin.and_then(|o| url::Url::parse(o).ok()).filter(|o| matches!(o.scheme(), "http" | "https"));
        let base = origin.as_ref().and_then(|o| o.join(path).ok());
        let origin = origin.map(|o| o.origin().ascii_serialization()).unwrap_or_default();
        let mut hosts: Vec<String> = Vec::new();
        for h in std::iter::once(&origin).chain(others).filter(|h| !h.is_empty()) {
            if !hosts.contains(h) {
                hosts.push(h.clone());
            }
        }
        Listed { origin, base, list: Vec::new(), boxes: Vec::new(), viewport: (0, 0), hosts, fonts: Vec::new() }
    }

    /// A font a kept `@font-face` loads (made whole already): on one of the preview's hosts, or
    /// another site's by `https:`.
    fn font(&mut self, url: &str) {
        let kept = url::Url::parse(url).is_ok_and(|u| u.scheme() == "https" || self.hosts.contains(&u.origin().ascii_serialization()));
        if kept && self.fonts.len() < assets::MAX_FONTS && !self.fonts.iter().any(|f| f == url) {
            self.fonts.push(url.to_string());
        }
    }

    /// A picture shown, in a box of `shown` CSS pixels when the recorder measured one.
    fn add(&mut self, raw: &str, shown: Option<(u32, u32)>) {
        let Some(base) = &self.base else { return };
        let Ok(mut u) = base.join(raw.trim()) else { return };
        u.set_fragment(None);
        if !matches!(u.scheme(), "http" | "https") || u.origin().ascii_serialization() != self.origin || !picture_path_ok(&u[url::Position::BeforePath..]) {
            return;
        }
        let u = String::from(u);
        let at = match self.list.iter().position(|l| *l == u) {
            Some(at) => at,
            None if u.len() <= PICTURE_URL_MAX && self.list.len() < MAX_PICTURES => {
                self.list.push(u);
                self.boxes.push(None);
                self.list.len() - 1
            }
            None => return,
        };
        if let Some((w, h)) = shown {
            let b = self.boxes[at].get_or_insert((0, 0));
            *b = (b.0.max(w.min(assets::SHOWN_MAX)), b.1.max(h.min(assets::SHOWN_MAX)));
        }
    }

    /// The largest size each listed picture was shown at: its own box, else the viewport's.
    fn shown(&self) -> Vec<[u32; 2]> {
        let v = (self.viewport.0.clamp(1, assets::SHOWN_MAX), self.viewport.1.clamp(1, assets::SHOWN_MAX));
        self.boxes.iter().map(|b| b.map_or([v.0, v.1], |(w, h)| [w.max(1), h.max(1)])).collect()
    }

    /// An element's attributes as kept: the one picture it shows (`srcset`'s candidate nearest
    /// its recorded width above it, when it has one, else its `src`, else `srcset`'s last), and
    /// those its `style=` names.
    fn element(&mut self, of: &Known, a: &BTreeMap<String, String>) {
        if let Some(style) = a.get("style") {
            self.css(style);
        }
        if !of.picture {
            return;
        }
        let shown = a.get("data-roll-box").and_then(|b| {
            let (w, h) = b.split_once('x')?;
            Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
        });
        let width = shown.map(|(w, _)| w);
        let set = a.get("srcset").map(|s| candidates(s)).unwrap_or_default();
        let sized = width.and_then(|w| set.iter().filter_map(|(u, d)| Some((*u, d.strip_suffix('w')?.parse::<u32>().ok()?))).filter(|(_, d)| *d >= w).min_by_key(|(_, d)| *d).map(|(u, _)| u));
        let src = a.get("src").or_else(|| a.get("href")).or_else(|| a.get("xlink:href")).map(String::as_str);
        if let Some(u) = sized.or(src).or(set.last().map(|(u, _)| *u)) {
            self.add(u, shown);
        }
    }

    /// One attribute changed on a node already known.
    fn changed(&mut self, of: &Known, name: &str, value: &str) {
        match name.to_ascii_lowercase().as_str() {
            "style" => self.css(value),
            "src" | "href" | "xlink:href" if of.picture => self.add(value, None),
            "srcset" if of.picture => {
                if let Some((u, _)) = candidates(value).last() {
                    self.add(u, None);
                }
            }
            _ => {}
        }
    }

    /// The URLs a cleaned stylesheet keeps, read as [`css`] reads them: its fonts, and its
    /// pictures (one it had to escape is no plain URL, and isn't one).
    fn css(&mut self, text: &str) {
        for (font, u) in css::urls(text, &self.hosts) {
            if u.contains(['"', '\\']) {
                continue;
            }
            if font { self.font(&u) } else { self.add(&u, None) }
        }
    }
}

/// A `srcset`'s candidates: a URL and its descriptor (`640w`, `2x`, or none), split as the player
/// splits them.
fn candidates(set: &str) -> Vec<(&str, &str)> {
    set.split(',').filter_map(|c| {
        let mut parts = c.split_whitespace();
        Some((parts.next()?, parts.next().unwrap_or("")))
    }).collect()
}

/// A path (and query) roll asks of a preview's service for a replay's picture: its own, never
/// roll's (`/__roll/`), nor one a browser would read as another host's (`//host`).
pub fn picture_path_ok(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//") && !path.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("/__roll/")) && path.len() <= PICTURE_URL_MAX && path.bytes().all(|b| b.is_ascii_graphic())
}

/// What a page sent as its recording, checked and made safe to keep: its shape and size, masked
/// by the recorder's own rules whatever the recorder did, and nothing active in it, with the
/// pictures it shows from `origin` (where its page was served from) listed, and the fonts it
/// loads from there or from `hosts` (the preview's other services' origins). Canvases' pictures
/// only with `canvas` (the project's `replay_canvas`, read as it's kept: never the page's word);
/// without, a canvas plays as a box. The JSON that's kept.
pub fn clean(bytes: &[u8], origin: Option<&str>, hosts: &[String], canvas: bool) -> Result<String, String> {
    if bytes.len() > MAX {
        return Err(format!("a recording is {} MiB at most", MAX >> 20));
    }
    let mut rec: Recording = serde_json::from_slice(bytes).map_err(|e| format!("not a recording: {e}"))?;
    if rec.v != 1 {
        return Err("a recording is version 1".into());
    }
    if rec.events.len() > MAX_EVENTS {
        return Err(format!("a recording is {MAX_EVENTS} events at most"));
    }
    if !matches!(rec.events.first(), Some(Event::Snap { .. })) {
        return Err("a recording starts with a snapshot".into());
    }
    // The page's path only, as a note's is.
    rec.path = page_path(&rec.path);
    let mut known: HashMap<u32, Known> = HashMap::new();
    let mut listed = Listed::new(origin, hosts, &rec.path);
    let hosts = listed.hosts.clone();
    let mut kept = Kept::default();
    // Canvases' pictures kept: how many, and their bytes, from the recording's start.
    let (mut pictures, mut picture_bytes) = (0usize, 0usize);
    let mut seen = 0usize;
    let mut count = |n: usize| {
        seen += n;
        if seen > MAX_NODES { Err(format!("a recording names {MAX_NODES} nodes at most")) } else { Ok(()) }
    };
    let mut keep = vec![true; rec.events.len()];
    let at = rec.at;
    for (e, keep) in rec.events.iter_mut().zip(keep.iter_mut()) {
        match e {
            Event::Snap { nodes, w, h, .. } => {
                listed.viewport = (listed.viewport.0.max(*w), listed.viewport.1.max(*h));
                count(nodes.len())?;
                known.clear();
                kept = Kept::default();
                *nodes = std::mem::take(nodes).into_iter().filter_map(|n| node(n, &mut known, &mut kept, &hosts)).collect();
                list(nodes, &known, &mut listed);
            }
            Event::Mut { rm, add, attr: attrs, text, .. } => {
                count(rm.len() + add.len() + attrs.len() + text.len())?;
                // A node taken out and put back keeps what was known of it until it's added again.
                *add = std::mem::take(add).into_iter().filter_map(|n| node(n, &mut known, &mut kept, &hosts)).collect();
                list(add, &known, &mut listed);
                *attrs = std::mem::take(attrs)
                    .into_iter()
                    .filter_map(|(id, name, value)| {
                        let of = known.get_mut(&id).filter(|k| !k.text && !k.root)?;
                        // An input that becomes a password field (or was one) stays one: a
                        // "show password" switch doesn't make its value a word to keep.
                        if name.eq_ignore_ascii_case("type") && of.field != Field::None && of.field != Field::Textarea {
                            let now = field_of("input", &BTreeMap::from([("type".to_string(), value.clone().unwrap_or_default())]));
                            of.field = if of.field == Field::Password { Field::Password } else { now };
                        }
                        let of = *of;
                        // Which `<style>` one copies is said when it's made, never changed.
                        if !name_ok(&name, 64) || name.eq_ignore_ascii_case("data-roll-same") {
                            return None;
                        }
                        match value {
                            Some(v) => attr(&name, &v, &of).map(|v| (id, name, Some(v))),
                            None => Some((id, name, None)),
                        }
                    })
                    .collect();
                for (id, name, value) in attrs.iter() {
                    if let (Some(of), Some(v)) = (known.get(id), value) {
                        listed.changed(of, name, v);
                    }
                }
                *text = std::mem::take(text)
                    .into_iter()
                    .filter_map(|(id, value)| {
                        let k = known.get(&id).copied().filter(|k| k.text)?;
                        let value = text_of(&k, &value, &hosts);
                        if k.css && !copy_text(&mut known, &mut kept, k.of, value.len(), k.len) {
                            return None;
                        }
                        known.entry(id).and_modify(|k| k.len = value.len());
                        Some((id, value))
                    })
                    .collect();
                for (id, value) in text.iter() {
                    if known.get(id).is_some_and(|k| k.css) {
                        listed.css(value);
                    }
                }
            }
            // Only where the project records canvases, a canvas's that was kept outside a masked
            // region, of a type the player draws, within the caps.
            Event::Canvas { id, d, .. } => {
                *keep = canvas
                    && known.get(id).is_some_and(|k| k.canvas && !k.masked) && canvas_picture_ok(d) && pictures < MAX_CANVAS_FRAMES && picture_bytes + d.len() <= MAX_CANVAS_BYTES;
                if *keep {
                    pictures += 1;
                    picture_bytes += d.len();
                }
            }
            // A selector only in roll's grammar: anything else names nothing.
            Event::Click { sel, .. } => {
                if sel.as_deref().is_some_and(|s| !selector_ok(s)) {
                    *sel = None;
                }
            }
            // A password field roll can't name is kept unnamed: a flow still stops there.
            Event::Input { sel, pw, .. } => {
                *pw = (*pw != 0) as u32;
                if *pw != 0 && !selector_ok(sel) {
                    sel.clear();
                }
                *keep = selector_ok(sel) || (*pw != 0 && sel.is_empty());
            }
            Event::Key { sel, key, .. } => *keep = selector_ok(sel) && FLOW_KEYS.contains(&key.as_str()),
            // A line on one line, as long as the recorder sends one (the last [`LOG_ERRORS`] of
            // them, below): what keeps it masks the preview's values in it first, then cuts it to
            // a note's line ([`session_log`], [`for_note`]), so a cut never leaves part of a value.
            Event::Error { m, .. } => {
                *m = raw_line(m);
                *keep = !m.is_empty();
            }
            // The same, of a console's error or warning (the last [`LOG_CONSOLE`]).
            Event::Console { l, m, .. } => {
                *m = raw_line(m);
                *keep = !m.is_empty() && matches!(l.as_str(), "error" | "warn");
            }
            // A page's path as the recording's own is (the last [`LOG_NAVS`]).
            Event::Nav { path, .. } => *path = page_path(path),
            // Only roll says what its proxy answered.
            Event::Req { .. } => *keep = false,
            // What the browser timed, as a kept recording may say it: a request made by the
            // moment, its URL reduced, its numbers within reason, its phases inside it.
            Event::Res { t, ms, u, r, sv, i, s, z, p } => {
                *ms = (*ms).min(RESOURCE_MS_MAX);
                if r.len() != LINE_ID_LEN || !r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                    r.clear();
                }
                // Only roll says which of the preview's services it went to.
                sv.clear();
                if !RESOURCE_KINDS.contains(&i.as_str()) {
                    *i = "other".into();
                }
                if !(100..=599).contains(s) {
                    *s = 0;
                }
                if *z > RESOURCE_SIZE_MAX {
                    *z = 0;
                }
                *p = p.and_then(|p| phases(p, *ms));
                match resource_url(u, origin, &hosts) {
                    Some(c) if *t <= at => *u = c,
                    _ => *keep = false,
                }
            }
            Event::Size { w, h, .. } => listed.viewport = (listed.viewport.0.max(*w), listed.viewport.1.max(*h)),
            // Only roll says where a flow's steps were.
            Event::Step { .. } => *keep = false,
            Event::Scroll { .. } | Event::Move { .. } => {}
        }
    }
    // The last so many of each kind of line: the earliest go.
    keep_last(&rec.events, &mut keep, LOG_ERRORS, |e| matches!(e, Event::Error { .. }));
    keep_last(&rec.events, &mut keep, LOG_CONSOLE, |e| matches!(e, Event::Console { .. }));
    keep_last(&rec.events, &mut keep, LOG_NAVS, |e| matches!(e, Event::Nav { .. }));
    // The newest requests the browser timed, within their count and bytes; the rest counted.
    let timed = |e: &Event| matches!(e, Event::Res { .. });
    let before = keep.iter().zip(&rec.events).filter(|(k, e)| **k && timed(e)).count();
    keep_last(&rec.events, &mut keep, LOG_RESOURCES, timed);
    let mut bytes = 0usize;
    for (e, k) in rec.events.iter().zip(keep.iter_mut()).rev() {
        if *k && timed(e) {
            bytes += serde_json::to_string(e).map_or(usize::MAX, |s| s.len() + 1);
            *k = bytes <= RESOURCE_BYTES;
        }
    }
    let after = keep.iter().zip(&rec.events).filter(|(k, e)| **k && timed(e)).count();
    rec.res_dropped = rec.res_dropped.min(1_000_000).saturating_add((before - after) as u32);
    let mut keep = keep.into_iter();
    rec.events.retain(|_| keep.next().unwrap_or(false));
    rec.shown = listed.shown();
    rec.pictures = listed.list;
    rec.fonts = listed.fonts;
    serde_json::to_string(&rec).map_err(|e| e.to_string())
}

/// Of the events `of` picks that are kept, the last `most` only: the earliest go.
fn keep_last(events: &[Event], keep: &mut [bool], most: usize, of: impl Fn(&Event) -> bool) {
    let n = events.iter().zip(keep.iter()).filter(|(e, k)| **k && of(e)).count();
    let mut over = n.saturating_sub(most);
    for (e, k) in events.iter().zip(keep.iter_mut()) {
        if over > 0 && *k && of(e) {
            *k = false;
            over -= 1;
        }
    }
}

/// A page's path as a recording keeps it: no query or fragment, no space or control character,
/// 300 characters at most, from `/`.
fn page_path(path: &str) -> String {
    format!("/{}", path.split(['?', '#']).next().unwrap_or("").trim_start_matches('/')).chars().filter(|c| !c.is_whitespace() && !c.is_control()).take(300).collect()
}

/// A request's URL as a recording keeps it: its page's own origin's as its path ([`page_path`]),
/// another host's as its origin (parsed: an `http:` or `https:` host, its name in ASCII, no user or
/// password) and path; never a query or a fragment. A host that isn't one of the preview's own
/// (`hosts`, its services' origins) has every segment of its path that looks like a credential
/// masked ([`without_credentials`]). `None` for anything else.
fn resource_url(u: &str, origin: Option<&str>, hosts: &[String]) -> Option<String> {
    if u.starts_with('/') && !u.starts_with("//") {
        return Some(page_path(u));
    }
    let url = url::Url::parse(u).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let of = url.origin().ascii_serialization();
    if of.len() > ORIGIN_MAX {
        return None;
    }
    let same = |o: &str| url::Url::parse(o).ok().is_some_and(|o| o.origin().ascii_serialization() == of);
    // The recorder's own mask, which parsing percent-encodes.
    let path = page_path(&url.path().replace("%E2%80%A6", MASKED_SEGMENT));
    Some(if origin.is_some_and(same) {
        path
    } else if hosts.iter().any(|h| same(h)) {
        format!("{of}{path}")
    } else {
        format!("{of}{}", without_credentials(&path))
    })
}

/// What a segment of another host's path that looks like a credential is kept as.
const MASKED_SEGMENT: &str = "…";

/// Another host's path with every segment that looks like a credential ([`credential_like`]) as
/// `…`, the last one keeping its file extension (`….jpg`): an image CDN's signature
/// (`/image/upload/s--SIG--/…`), a magic link's token (`/verify/<token>`). The recorder masks them
/// the same way (`recorder.js`, `withoutCredentials`); this is the rule, since the upload is the
/// page's word.
pub fn without_credentials(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len() - 1;
    let masked = segments.iter().enumerate().map(|(n, seg)| {
        if n == last
            && let Some((stem, ext)) = seg.rsplit_once('.')
            && (1..=8).contains(&ext.len())
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && credential_like(stem)
        {
            return format!("{MASKED_SEGMENT}.{ext}");
        }
        if credential_like(seg) {
            return MASKED_SEGMENT.to_string();
        }
        seg.to_string()
    });
    masked.collect::<Vec<_>>().join("/")
}

/// Whether a path's segment looks like a credential, read with its percent-escapes decoded, each
/// of its `:`-joined parts (a signer's `value:time:signature`) on its own: 16 or more of
/// `[A-Za-z0-9_-]` with a digit and both cases, or 32 or more with a digit and a letter that
/// aren't a slug ([`slug`]); `--` in it, unless it's between lowercase words (`icons--sprite`); a
/// JWT's shape (three parts of `[A-Za-z0-9_-]`, the first 8 or more and the second 8 or more or the
/// last 20 or more, as itsdangerous's), unless every part is a lowercase word
/// (`react-dom.production.min`); 12 or more hex digits; or 20 or more of base64's alphabets
/// (`[A-Za-z0-9+/=_-]`) with both cases, a `+`, `/` or `=`, or a digit and not a slug.
fn credential_like(seg: &str) -> bool {
    percent_decoded(seg).split(|b| *b == b':').any(credential_part)
}

/// `seg`'s bytes with every `%XX` decoded (the rest as they are).
fn percent_decoded(seg: &str) -> Vec<u8> {
    let (b, mut out, mut i) = (seg.as_bytes(), Vec::with_capacity(seg.len()), 0);
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).and_then(|c| hex(*c)), b.get(i + 2).and_then(|c| hex(*c))) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Words and numbers joined by `-` or `_` (`2024-year-in-review`): each part all lowercase
/// letters or all digits.
fn slug(s: &[u8]) -> bool {
    s.split(|b| *b == b'-' || *b == b'_').all(|p| !p.is_empty() && (p.iter().all(u8::is_ascii_lowercase) || p.iter().all(u8::is_ascii_digit)))
}

/// [`credential_like`] of one `:`-joined part, decoded.
fn credential_part(s: &[u8]) -> bool {
    let b64url = |b: &u8| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_';
    let has = |f: fn(&u8) -> bool| s.iter().any(f);
    let (digit, upper, lower) = (has(u8::is_ascii_digit), has(u8::is_ascii_uppercase), has(u8::is_ascii_lowercase));
    // Lowercase letters, digits and `-_.`, with a letter: a word as file names and slugs have them.
    let word = |p: &[u8]| !p.is_empty() && p.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(b)) && p.iter().any(u8::is_ascii_lowercase);
    let parts: Vec<&[u8]> = s.split(|b| *b == b'.').collect();
    let dashes: Vec<&[u8]> = split_on(s, b"--");
    (s.len() >= 16 && s.iter().all(b64url) && digit && ((upper && lower) || (s.len() >= 32 && !slug(s))))
        || (dashes.len() > 1 && !dashes.iter().all(|p| word(p)))
        || (parts.len() == 3
            && parts.iter().all(|p| !p.is_empty() && p.iter().all(b64url))
            && !parts.iter().all(|p| p.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(b)))
            && parts[0].len() >= 8
            && (parts[1].len() >= 8 || parts[2].len() >= 20))
        || (s.len() >= 12 && s.iter().all(u8::is_ascii_hexdigit))
        || (s.len() >= 20 && s.iter().all(|b| b64url(b) || b"+/=".contains(b)) && ((upper && lower) || s.iter().any(|b| b"+/=".contains(b)) || (digit && !slug(s))))
}

/// `s` split at each `sep`.
fn split_on<'a>(s: &'a [u8], sep: &[u8]) -> Vec<&'a [u8]> {
    let (mut out, mut from, mut i) = (Vec::new(), 0, 0);
    while i + sep.len() <= s.len() {
        if &s[i..i + sep.len()] == sep {
            out.push(&s[from..i]);
            i += sep.len();
            from = i;
        } else {
            i += 1;
        }
    }
    out.push(&s[from..]);
    out
}

/// A request's phases inside its `ms`: each starts within it and ends by its end; none at all
/// when the browser gave none (every one `[0, 0]`).
fn phases(p: Phases, ms: u64) -> Option<Phases> {
    let p = p.map(|[from, len]| {
        let from = from.min(ms);
        [from, len.min(ms - from)]
    });
    p.iter().any(|[from, len]| *from > 0 || *len > 0).then_some(p)
}

/// The most of a page's error or console line a cleaned recording keeps (the recorder's
/// `LINE_MAX`): what's masked before it's cut to a note's line.
pub const LINE_RAW: usize = 2000;

/// A page's line on one line, at most [`LINE_RAW`] characters.
fn raw_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LINE_RAW).collect()
}

/// A page's line as a kept session says it: the preview's values masked in it as it came (up to
/// [`LINE_RAW`], ten times a note's line: a value the recorder's cut split is past the next one),
/// then cut to a note's line.
fn masked_line(m: &str, masks: &[String]) -> String {
    crate::notes::page_line(&code_control::ci::mask(m, masks))
}

/// A cleaned recording as a note keeps it: without its console's lines (a kept session's
/// timeline), its errors' words and its page changes' paths masked with `masks` (the preview's
/// values) as a kept session's are ([`session_log`]), each error then a note's line. Without
/// `masks` (they couldn't be read) none of its errors or page changes is kept: no line without
/// its masks.
pub fn for_note(json: &str, masks: Option<&[String]>) -> String {
    let Ok(mut rec) = serde_json::from_str::<Recording>(json) else { return json.to_string() };
    rec.events.retain(|e| !matches!(e, Event::Console { .. } | Event::Res { .. }));
    rec.res_dropped = 0;
    let Some(masks) = masks else {
        rec.events.retain(|e| !matches!(e, Event::Error { .. } | Event::Nav { .. }));
        return serde_json::to_string(&rec).unwrap_or_else(|_| json.to_string());
    };
    for e in &mut rec.events {
        match e {
            Event::Error { m, .. } => *m = masked_line(m, masks),
            Event::Nav { path, .. } => *path = page_path(&code_control::ci::mask(path, masks)),
            _ => {}
        }
    }
    serde_json::to_string(&rec).unwrap_or_else(|_| json.to_string())
}

/// The pictures in nodes just read in: an element's, and a `<style>`'s text's.
fn list(nodes: &[Node], known: &HashMap<u32, Known>, listed: &mut Listed) {
    for n in nodes {
        let Some(k) = known.get(&n.i) else { continue };
        match &n.x {
            Some(x) if k.css => listed.css(x),
            Some(_) => {}
            None => listed.element(k, &n.a),
        }
    }
}

/// A cleaned recording's page and how long it runs (ms, from its first event to its moment).
pub fn summary(json: &str) -> (String, u64) {
    #[derive(Deserialize)]
    struct At {
        t: u64,
    }
    #[derive(Deserialize)]
    struct Summary {
        path: String,
        at: u64,
        events: Vec<At>,
    }
    serde_json::from_str::<Summary>(json).map(|s| (s.path, s.at.saturating_sub(s.events.first().map_or(s.at, |e| e.t)))).unwrap_or_default()
}

/// What roll's proxy says of a kept session's requests ([`session_log`]).
#[derive(Default)]
pub struct Proxied {
    /// Its visitor's own requests through roll (newest first, as the proxy kept them; their
    /// paths masked as a note's are): placed on the recording's clock, joined where the browser
    /// timed them too.
    pub own: Vec<crate::RequestLine>,
    /// The preview's other lines then (the same), each kept only where the page's browser names
    /// it by its id: a request to a sibling service, which keeps no visit of its own.
    pub named: Vec<crate::RequestLine>,
    /// When roll got the upload (ms), which the page sent at its moment.
    pub received: i64,
    /// The service the page is of.
    pub service: String,
    /// The preview's services' origins (name, origin as a browser serializes it): a request to
    /// another of them is that service's.
    pub origins: Vec<(String, String)>,
}

/// What a kept session's timeline holds besides what its page heard: the requests roll's proxy
/// answered its visitor (`proxied`), every one sent in the time it covers, each on the
/// recording's clock at when it was sent: its network waterfall. Each one the page's browser timed
/// too is one row: roll's line with the browser's timing ([`join`]). Within [`LOG_REQUESTS`],
/// [`LOG_BYTES`] and the recording's [`MAX`], the failed or slow ones first, then the newest; the
/// browser's rows of the others stay as it timed them. Its errors', console lines', page changes'
/// and requests' words are masked with `masks` (the preview's values, as its note's lines are).
/// Without `masks` (they couldn't be read) none of them is kept: no line without its masks. Only
/// ever a cleaned recording ([`clean`]).
pub fn session_log(json: &str, masks: Option<&[String]>, proxied: &Proxied) -> String {
    let Ok(mut rec) = serde_json::from_str::<Recording>(json) else { return json.to_string() };
    let first = rec.events.first().map_or(rec.at, |e| e.t());
    let Some(masks) = masks else {
        rec.events.retain(|e| !matches!(e, Event::Error { .. } | Event::Console { .. } | Event::Nav { .. } | Event::Res { .. }));
        return serde_json::to_string(&rec).unwrap_or_else(|_| json.to_string());
    };
    let page = base_service(&proxied.service);
    for e in &mut rec.events {
        match e {
            Event::Error { m, .. } | Event::Console { m, .. } => *m = masked_line(m, masks),
            Event::Nav { path, .. } => *path = page_path(&code_control::ci::mask(path, masks)),
            Event::Res { u, sv, .. } => {
                // One of the preview's other services': its path, said as that service's.
                if let Some((name, path)) = sibling(u, &proxied.origins) {
                    *sv = if base_service(name) == page { String::new() } else { name.to_string() };
                    *u = path;
                }
                *u = masked_url(u, masks);
            }
            _ => {}
        }
    }
    // Each of roll's lines, placed on the recording's clock where it was sent in the time it covers
    // (its visitor's own only), with the browser's timing of it once joined.
    let place = |l: &crate::RequestLine| {
        let sent = l.at - l.ms as i64;
        u64::try_from(rec.at as i64 - (proxied.received - sent)).ok().filter(|t| (first..=rec.at).contains(t))
    };
    let mut lines: Vec<Line> = proxied.own.iter().map(|l| Line { l, t: place(l), res: None }).chain(proxied.named.iter().map(|l| Line { l, t: None, res: None })).collect();
    let (timed, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut rec.events).into_iter().partition(|e| matches!(e, Event::Res { .. }));
    rec.events = rest;
    let mut apart = Vec::new();
    for r in timed {
        match join(&r, &lines, page) {
            Some(n) => lines[n].res = Some(r),
            None => apart.push(r),
        }
    }
    let mut budget = LOG_BYTES.min(MAX.saturating_sub(json.len()));
    let mut added = Vec::new();
    let mut full = false;
    let (bad, fine): (Vec<_>, Vec<_>) = lines.into_iter().partition(|x| worth_a_line(x.l));
    for Line { l, t, res } in bad.into_iter().chain(fine) {
        let Some(t) = t.or(res.as_ref().map(Event::t)) else { continue };
        let sv = if base_service(&l.service) == page { String::new() } else { l.service.clone() };
        let mut e = Event::Req { t, method: l.method.clone(), path: l.path.clone(), status: l.status, ms: l.ms, sv, i: String::new(), z: 0, p: None };
        if let (Some(Event::Res { t, ms, i, z, p, .. }), Event::Req { t: rt, ms: rms, i: ri, z: rz, p: rp, .. }) = (&res, &mut e) {
            (*rt, *rms, *ri, *rz, *rp) = (*t, *ms, i.clone(), *z, *p);
        }
        let n = serde_json::to_string(&e).map_or(usize::MAX, |s| s.len() + 1);
        full = full || added.len() == LOG_REQUESTS || n > budget;
        if full {
            // Past roll's caps: the browser's row of it, as it timed it.
            apart.extend(res);
            continue;
        }
        budget -= n;
        added.push(e);
    }
    // The browser's rows roll has no line of (other hosts', its own roll's other node served),
    // with nothing of roll's id left.
    for mut r in apart {
        if let Event::Res { r: id, .. } = &mut r {
            id.clear();
        }
        added.push(r);
    }
    // In time with the rest, after what happened at the same moment.
    added.sort_by_key(Event::t);
    let mut events = Vec::with_capacity(rec.events.len() + added.len());
    let mut added = added.into_iter().peekable();
    for e in std::mem::take(&mut rec.events) {
        while added.peek().is_some_and(|a| a.t() < e.t()) {
            events.extend(added.next());
        }
        events.push(e);
    }
    events.extend(added);
    rec.events = events;
    serde_json::to_string(&rec).unwrap_or_else(|_| json.to_string())
}

/// One of roll's lines as a session's timeline places it: when it was sent on the recording's
/// clock (none where it isn't placed by time: outside the replay, or another visit's), and the
/// browser's timing of it once joined.
struct Line<'a> {
    l: &'a crate::RequestLine,
    t: Option<u64>,
    res: Option<Event>,
}

/// A service by its name, not the push it's pinned to (`web@<rev>`: skew protection's).
fn base_service(s: &str) -> &str {
    s.split_once('@').map_or(s, |(name, _)| name)
}

/// The preview's service (`origins`) a request to another origin (`u`, a cleaned URL) went to, and
/// its path there.
fn sibling<'a>(u: &str, origins: &'a [(String, String)]) -> Option<(&'a str, String)> {
    let at = u.find("://").map(|s| u[s + 3..].find('/').map_or(u.len(), |n| s + 3 + n))?;
    origins.iter().find(|(_, o)| *o == u[..at]).map(|(name, _)| (name.as_str(), page_path(&u[at..])))
}

/// Which of roll's lines (none joined yet) a request the browser timed (`r`) is. The one its
/// answer's `Server-Timing` named (`r`'s id), whatever their times. Without an id (an older
/// recorder's, a browser that didn't say), one placed by time: the same service (the page's own,
/// or the sibling `r` went to) and path, a method it could have been made with (a `fetch`, an XHR
/// or a beacon any; whatever else made it, a `GET`), and times overlapping (within
/// [`JOIN_SLACK_MS`]); the nearest in time. An id roll has no line of joins nothing.
fn join(r: &Event, lines: &[Line], page: &str) -> Option<usize> {
    let Event::Res { t, ms, u, r: id, sv, i, .. } = r else { return None };
    let open = lines.iter().enumerate().filter(|(_, x)| x.res.is_none());
    if !id.is_empty() {
        return open.filter(|(_, x)| x.l.id.as_deref() == Some(id.as_str())).map(|(n, _)| n).next();
    }
    if !u.starts_with('/') {
        return None;
    }
    let service = if sv.is_empty() { page } else { base_service(sv) };
    let any = matches!(i.as_str(), "fetch" | "xmlhttprequest" | "beacon" | "other");
    open.filter_map(|(n, x)| {
        let qt = x.t?;
        (base_service(&x.l.service) == service && page_path(&x.l.path) == *u && (any || x.l.method == "GET") && qt <= t + ms + JOIN_SLACK_MS && *t <= qt + x.l.ms + JOIN_SLACK_MS).then_some((n, qt.abs_diff(*t)))
    })
    .min_by_key(|(_, d)| *d)
    .map(|(n, _)| n)
}

/// A request's URL kept with the preview's values masked in it (`masks`), as a page's path is: its
/// path, or another host's origin and its path.
fn masked_url(u: &str, masks: &[String]) -> String {
    let at = u.find("://").map_or(0, |s| u[s + 3..].find('/').map_or(u.len(), |n| s + 3 + n));
    format!("{}{}", code_control::ci::mask(&u[..at], masks), page_path(&code_control::ci::mask(&u[at..], masks)))
}

/// A failed flow's run's recording as a flows' run hands it back (docs/previews.md, "A failed
/// flow's run as a replay"): which flow, the recorder's JSON as the page gave it (the page's word,
/// cleaned as a session's before anything keeps it: [`flow_run`]), and when each of the steps up
/// to where it stopped started on that page's clock (`shot.js`'s word).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowTake {
    pub flow: String,
    pub steps: Vec<StepAt>,
    pub json: String,
}

/// When a flow's step `n` (1 on, checkpoints counted) started, on its recording's clock (ms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepAt {
    pub n: u32,
    pub t: u64,
}

/// The most a flows' run's recordings line may be (`$OUT.recordings.json`): `shot.js`'s 8 MiB of
/// them (5 flows at most, each within [`MAX`]), and their steps.
pub const FLOW_LINE_MAX: usize = (8 << 20) + (64 << 10);
/// The most recordings a flows' run hands back, and the most steps one says (a flow's 30).
pub const FLOW_TAKES: usize = 5;
const FLOW_STEPS: usize = 30;

/// A flows' run's recordings line (`{<flow>: {steps: [{n, t}], recording}}`), read by shape: each
/// flow's name roll's, its recording within [`MAX`], at most [`FLOW_TAKES`] of them; nothing when
/// the line isn't that or is past [`FLOW_LINE_MAX`].
pub fn flow_takes(line: &str) -> Vec<FlowTake> {
    #[derive(Deserialize)]
    struct Said<'a> {
        #[serde(default)]
        steps: Vec<StepAt>,
        #[serde(borrow)]
        recording: &'a serde_json::value::RawValue,
    }
    if line.len() > FLOW_LINE_MAX {
        return Vec::new();
    }
    let Ok(said) = serde_json::from_str::<BTreeMap<String, Said<'_>>>(line) else { return Vec::new() };
    said.into_iter()
        .filter(|(flow, s)| crate::settings::state_name_ok(flow) && s.recording.get().len() <= MAX)
        .take(FLOW_TAKES)
        .map(|(flow, s)| FlowTake { flow, steps: s.steps.into_iter().take(FLOW_STEPS).collect(), json: s.recording.get().to_string() })
        .collect()
}

/// A failed flow's run's recording as it's kept beside its run: cleaned as a session's is
/// ([`clean`]: no origin of its own, since its page was served inside the run's container, so
/// it lists no pictures or fonts for roll to keep, and its canvases play as boxes), its lines
/// masked with `masks` (the preview's values) as a kept session's are and none of them kept
/// without them ([`session_log`]), then `take`'s steps placed on its clock, each after what
/// happened at the same moment, with `failed`'s words on the step it failed at (at its moment
/// where it has none: a page that broke before it started). Its JSON.
pub fn flow_run(take: &FlowTake, failed: &crate::flows::FlowFailure, masks: Option<&[String]>) -> Result<String, String> {
    let json = clean(take.json.as_bytes(), None, &[], false)?;
    let json = session_log(&json, masks, &Proxied::default());
    let mut rec: Recording = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    let first = rec.events.first().map_or(rec.at, Event::t);
    let why = |n: u32| if n == failed.step { crate::notes::page_line(&failed.why) } else { String::new() };
    let mut steps: Vec<Event> = take.steps.iter().filter(|s| s.t <= rec.at && s.n <= failed.step).map(|s| Event::Step { t: s.t.max(first), n: s.n, why: why(s.n) }).collect();
    if !take.steps.iter().any(|s| s.n == failed.step && s.t <= rec.at) {
        steps.push(Event::Step { t: rec.at, n: failed.step, why: why(failed.step) });
    }
    steps.sort_by_key(Event::t);
    let mut events = Vec::with_capacity(rec.events.len() + steps.len());
    let mut steps = steps.into_iter().peekable();
    for e in std::mem::take(&mut rec.events) {
        while steps.peek().is_some_and(|s| s.t() < e.t()) {
            events.extend(steps.next());
        }
        events.push(e);
    }
    events.extend(steps);
    rec.events = events;
    serde_json::to_string(&rec).map_err(|e| e.to_string())
}

/// A failed or slow request.
pub fn worth_a_line(l: &crate::RequestLine) -> bool {
    l.status >= 400 || l.ms >= SLOW_MS
}

/// What a kept session's list says of its timeline, searches and filters by: its errors' words
/// (each once, in order), how many requests and console lines it shows, its requests' paths
/// (each once, [`SUMMARY_PATHS`] at most), its console lines' words (each once, in order, within
/// [`SUMMARY_CONSOLE_BYTES`]: masked as the recording's are, since it's made from the kept one)
/// and what its person did ([`Did`]). Sealed beside the recording, so neither a search nor a
/// filter opens one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogSummary {
    pub errors: Vec<String>,
    pub requests: usize,
    #[serde(default)]
    pub console: usize,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub console_lines: Vec<String>,
    #[serde(default)]
    pub did: Vec<Did>,
}

/// One thing a session's person did or met, and when (on its recording's clock, ms): the first
/// time and the last. `k`: `click` (`v`: the selector), `visit` (`v`: the page's path), `error`
/// (an uncaught one; `v` empty) or `status` (`v`: a request's status, as digits).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Did {
    pub k: String,
    #[serde(default)]
    pub v: String,
    pub first: u64,
    pub last: u64,
}

/// A step a project's sessions are filtered by (`did`, `then`): `click:<selector>`,
/// `visit:<path>`, `error`, or `status:<n>` (a request answered `n` or more).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Click(String),
    Visit(String),
    Error,
    Status(u16),
}

impl Step {
    /// A step as a filter names it, or `None`.
    pub fn parse(s: &str) -> Option<Step> {
        if s == "error" {
            return Some(Step::Error);
        }
        let (k, v) = s.split_once(':')?;
        match k {
            "click" if selector_ok(v) => Some(Step::Click(v.to_string())),
            "visit" if v.starts_with('/') && v.len() <= 300 => Some(Step::Visit(page_path(v))),
            "status" => v.parse::<u16>().ok().filter(|n| (100..=599).contains(n)).map(Step::Status),
            _ => None,
        }
    }

    /// The first and last time a session's summary says this happened, or `None`.
    pub fn when(&self, s: &LogSummary) -> Option<(u64, u64)> {
        let hits = s.did.iter().filter(|d| match self {
            Step::Click(sel) => d.k == "click" && d.v == *sel,
            Step::Visit(path) => d.k == "visit" && d.v == *path,
            Step::Error => d.k == "error",
            Step::Status(n) => d.k == "status" && d.v.parse::<u16>().is_ok_and(|v| v >= *n),
        });
        hits.fold(None, |w, d| Some(w.map_or((d.first, d.last), |(f, l): (u64, u64)| (f.min(d.first), l.max(d.last)))))
    }
}

/// How many of `steps` a session's summary says its person did in order (a funnel's: each at or
/// after the one before). Each step is placed at a time the summary proves it happened at or
/// after the step before: its first time when that's late enough, else its last. So "A then B" is
/// the first A at or before the last B, and a longer funnel never counts a session that didn't do
/// its steps in order, though it can miss one whose step happened only between its first and its
/// last time.
pub fn reached(s: &LogSummary, steps: &[Step]) -> usize {
    let mut at = 0;
    for (n, step) in steps.iter().enumerate() {
        let Some((first, last)) = step.when(s) else { return n };
        at = match () {
            _ if first >= at => first,
            _ if last >= at => last,
            _ => return n,
        };
    }
    steps.len()
}

/// A kept recording's [`LogSummary`] (a session's, after [`session_log`]).
pub fn log_summary(json: &str) -> LogSummary {
    let Ok(rec) = serde_json::from_str::<Recording>(json) else { return LogSummary::default() };
    let mut s = LogSummary::default();
    // Each distinct thing once, with its first and last time (a recording holds at most so many
    // events: its 2 MiB bound this), then each kind cut to its most below.
    let mut did: Vec<Did> = Vec::new();
    let mut at: HashMap<(String, String), usize> = HashMap::new();
    let mut most: HashMap<&'static str, usize> = HashMap::new();
    let mut note = |k: &'static str, v: &str, t: u64, cap: usize| {
        most.insert(k, cap);
        match at.get(&(k.to_string(), v.to_string())) {
            Some(&i) => (did[i].first, did[i].last) = (did[i].first.min(t), did[i].last.max(t)),
            None => {
                at.insert((k.to_string(), v.to_string()), did.len());
                did.push(Did { k: k.into(), v: v.into(), first: t, last: t });
            }
        }
    };
    let mut navs = false;
    let mut console: Vec<&str> = Vec::new();
    for e in &rec.events {
        match e {
            Event::Error { t, m } => {
                if !s.errors.contains(m) {
                    s.errors.push(m.clone());
                }
                note("error", "", *t, 1);
            }
            Event::Console { m, .. } => {
                s.console += 1;
                console.push(m.as_str());
            }
            Event::Req { t, path, status, .. } => {
                s.requests += 1;
                if s.paths.len() < SUMMARY_PATHS && !s.paths.contains(path) {
                    s.paths.push(path.clone());
                }
                note("status", &status.to_string(), *t, DID_STATUSES);
            }
            Event::Click { t, sel: Some(sel), .. } => note("click", sel, *t, DID_CLICKS),
            Event::Nav { t, path } => {
                navs = true;
                note("visit", path, *t, DID_VISITS);
            }
            _ => {}
        }
    }
    // A recording from a recorder that told no page change: its page, all along.
    if !navs && let Some(first) = rec.events.first() {
        note("visit", &rec.path, first.t(), DID_VISITS);
        note("visit", &rec.path, rec.at, DID_VISITS);
    }
    // Past a kind's most, the half its person did first and the half they did last (a long
    // session's later clicks are as much its as its first): in the order they were first done.
    for (k, cap) in most {
        let of: Vec<usize> = (0..did.len()).filter(|&i| did[i].k == k).collect();
        if of.len() <= cap {
            continue;
        }
        let mut keep: std::collections::HashSet<usize> = of[..cap / 2].iter().copied().collect();
        let mut later = of[cap / 2..].to_vec();
        later.sort_by_key(|&i| std::cmp::Reverse(did[i].last));
        keep.extend(later.into_iter().take(cap - cap / 2));
        let mut i = 0;
        did.retain(|d| {
            i += 1;
            d.k != k || keep.contains(&(i - 1))
        });
    }
    s.did = did;
    // The newest console lines first, each once, while they fit; then in order again.
    let mut bytes = 0;
    for m in console.into_iter().rev() {
        if s.console_lines.iter().any(|l| l == m) {
            continue;
        }
        if s.console_lines.len() == LOG_CONSOLE || bytes + m.len() > SUMMARY_CONSOLE_BYTES {
            break;
        }
        bytes += m.len();
        s.console_lines.push(m.to_string());
    }
    s.console_lines.reverse();
    s
}

impl Event {
    fn t(&self) -> u64 {
        match self {
            Event::Snap { t, .. } | Event::Mut { t, .. } | Event::Scroll { t, .. } | Event::Move { t, .. } | Event::Click { t, .. } | Event::Input { t, .. } | Event::Key { t, .. } | Event::Size { t, .. } | Event::Canvas { t, .. } | Event::Error { t, .. } | Event::Console { t, .. } | Event::Nav { t, .. } | Event::Req { t, .. } | Event::Res { t, .. } | Event::Step { t, .. } => *t,
        }
    }
}

/// A cleaned recording ending at `at` on its clock instead (a session's moment a note was left
/// at, "Note this moment"): that its moment, clamped to what it holds, and the events after it
/// left out (the first, its snapshot, stays). Only ever a cleaned one: nothing is added.
pub fn until(json: &str, at: u64) -> Option<String> {
    let mut v: serde_json::Value = serde_json::from_str(json).ok()?;
    let first = v["events"].get(0)?["t"].as_u64()?;
    let at = at.clamp(first, v["at"].as_u64()?);
    let events = v["events"].as_array_mut()?;
    let mut n = 0;
    events.retain(|e| {
        n += 1;
        n == 1 || e["t"].as_u64().is_some_and(|t| t <= at)
    });
    v["at"] = at.into();
    serde_json::to_string(&v).ok()
}

/// A cleaned recording packed for its row (gzip, then base64: what's sealed).
pub fn pack(json: &str) -> String {
    use base64::Engine as _;
    use std::io::Write as _;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = gz.write_all(json.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap_or_default())
}

/// A packed recording read back: never more than a cleaned one can be (masking makes a
/// character three bytes at most, so [`MAX`] four times over), whatever the row says.
pub fn unpack(packed: &str) -> Option<String> {
    use base64::Engine as _;
    use std::io::Read as _;
    const MOST: usize = MAX * 4;
    let gz = base64::engine::general_purpose::STANDARD.decode(packed).ok()?;
    let mut json = String::new();
    flate2::read::GzDecoder::new(gz.as_slice()).take(MOST as u64 + 1).read_to_string(&mut json).ok()?;
    (json.len() <= MOST).then_some(json)
}

#[cfg(test)]
mod tests {
    /// A recording's CSS is the page's own words: kept as rules, with `data:` fonts, `https:`
    /// images and other sites' `https:` fonts (the player loads neither: roll serves what it
    /// kept), and nothing that loads another stylesheet, an `http:` font, or runs; however
    /// it's spelled, in the snapshot, a mutation and a `style=` attribute.
    #[test]
    fn inlined_css_keeps_data_fonts_and_https_images_and_nothing_else() {
        let sheet = concat!(
            r#"@import url("https://evil.example/a.css"); @\69mport "/b.css"; @IM/**/PORT "/c.css";"#,
            r#"@font-face{font-family:Own;src:url("data:font/woff2;base64,d09GMgABAAAAAA") format("woff2")}"#,
            r#"@font-face{font-family:Far;src:url(http://fonts.evil.example/far.woff2) format("woff2"),local(Far)}"#,
            r#"@font-face{font-family:Wide;src:url(https://fonts.example/wide.woff2) format("woff2")}"#,
            r#"@font-face{font-family:Odd;src:url(data:application/x-evil;base64,AAAA)}"#,
            r#".hero{background:url("https://cdn.example/hero.png") no-repeat}.dot{background:url(data:image/png;base64,iVBORw0KGgo=)}"#,
            r#".bad{background:u\72l(javascript:alert(1));width:EXPRESSION(alert(1));-moz-BINDING:url(https://cdn.example/x.xml#x);cursor:url(http://evil.example/c.cur),auto}"#,
            r#"svg{fill:url(#grad)}"#,
        );
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" },
                { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": sheet },
                { "i": 5, "p": 2, "n": "link", "a": { "rel": "stylesheet", "href": "https://web.preview.example/app.css" } },
                { "i": 6, "p": 1, "n": "body", "a": { "style": "background:url(javascript:alert(1));color:red" } },
            ] },
            { "k": "mut", "t": 5, "text": [[4, "@import url(https://evil.example/later.css); p{color:blue}"]] },
        ] });
        let out = super::clean(rec.to_string().as_bytes(), None, &[], true).unwrap();
        for gone in ["@import", "69mport", "evil.example", "javascript", "EXPRESSION", "BINDING", "x-evil", "\"link\"", "app.css"] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        for kept in ["data:font/woff2;base64,d09GMgABAAAAAA", "url(\\\"https://fonts.example/wide.woff2\\\")", "https://cdn.example/hero.png", "data:image/png;base64,iVBORw0KGgo=", "url(\\\"#grad\\\")", "local(Far)", "color:red", "p{color:blue}"] {
            assert!(out.contains(kept), "{kept} not in {out}");
        }
    }

    /// A replay's fonts from the preview's own hosts (its page's origin and its other services')
    /// and from other sites by `https:` are kept by URL and listed for roll to keep; another
    /// site's by `http:` is left out (`none`: its text plays in a fallback font), as is one at
    /// roll's own path, and a page's own list is never
    /// what's kept. The lists survive what keeping does next (a note's masking, a session's
    /// timeline), which masks the lines too: until 2026-12-09 a recording that listed a picture
    /// didn't read back there (`pictures` was a field it refused), so its lines went unmasked.
    #[test]
    fn a_replays_fonts_are_listed_from_its_own_hosts_and_other_sites_by_https() {
        let (own, api) = ("http://web.pv.test", "http://api.pv.test");
        let css = format!(
            "@font-face{{font-family:A;src:url(\"{own}/a.woff2\") format(\"woff2\")}}@font-face{{font-family:B;src:url({api}/fonts/b.woff2),local(B)}}\
             @font-face{{font-family:C;src:url(\"http://fonts.example/c.woff2\")}}@font-face{{font-family:D;src:url(\"{own}/__roll/d.woff2\")}}\
             @font-face{{font-family:E;src:url(\"https://fonts.example/e.woff2\")}}"
        );
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "fonts": ["https://fonts.example/z.woff2"], "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" }, { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": css },
                { "i": 5, "p": 1, "n": "body" }, { "i": 6, "p": 5, "n": "img", "a": { "src": "/hero.png" } },
            ] },
            { "k": "console", "t": 5, "l": "error", "m": "refused sk_live_123" },
            { "k": "error", "t": 6, "m": "bad sk_live_123" },
        ] });
        let out = super::clean(rec.to_string().as_bytes(), Some(own), &[api.to_string()], false).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["fonts"], serde_json::json!([format!("{own}/a.woff2"), format!("{api}/fonts/b.woff2"), "https://fonts.example/e.woff2"]), "{out}");
        let style = v["events"][0]["nodes"][3]["x"].as_str().unwrap();
        assert!(style.contains(&format!("url(\"{api}/fonts/b.woff2\")")) && !style.contains("http://fonts.example") && !style.contains("__roll"), "{style}");
        let masks = ["sk_live_123".to_string()];
        let note: serde_json::Value = serde_json::from_str(&super::for_note(&out, Some(&masks))).unwrap();
        let session: serde_json::Value = serde_json::from_str(&super::session_log(&out, Some(&masks), &Default::default())).unwrap();
        for kept in [&note, &session] {
            assert_eq!((&kept["fonts"], &kept["pictures"]), (&v["fonts"], &v["pictures"]), "{kept}");
            assert!(!kept.to_string().contains("sk_live_123"), "{kept}");
        }
    }

    /// A masked region's pictures are never kept nor listed for roll to serve: not by `src`,
    /// `srcset` or SVG's `xlink:href`, and not by its own `style=` (snapshot or mutation); the
    /// page's own outside it are, a stylesheet's too.
    #[test]
    fn a_masked_regions_pictures_are_never_kept_nor_listed() {
        let own = "https://web-pr1-shop.preview.example";
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" },
                { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": format!(".hero{{background:url(\"{own}/hero.png\")}}") },
                { "i": 5, "p": 2, "n": "div", "a": { "data-roll-mask": "" } },
                { "i": 6, "p": 5, "n": "img", "a": { "src": "/secret.png", "srcset": "/secret-2x.png 2x" } },
                { "i": 7, "p": 5, "n": "span", "a": { "style": format!("background:url(\"{own}/secret-bg.png\")") } },
                { "i": 8, "p": 5, "n": "image", "s": 1, "a": { "xlink:href": "/secret.svg" } },
                { "i": 9, "p": 2, "n": "span", "a": { "style": format!("background:url(\"{own}/badge.png\")") } },
            ] },
            { "k": "mut", "t": 5, "attr": [[7, "style", format!("background:url(\"{own}/secret-later.png\")")], [6, "src", "/secret-later.png"]] },
        ] });
        let out = super::clean(rec.to_string().as_bytes(), Some(own), &[], true).unwrap();
        assert!(!out.contains("secret"), "{out}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["pictures"], serde_json::json!([format!("{own}/hero.png"), format!("{own}/badge.png")]), "{out}");
    }

    /// A web component's shadow root is cleaned as the document is, in the snapshot and in one
    /// attached later: no script, no handler, no `@import` in its CSS, a masked host's words
    /// masked in it; and shadow roots nested past the depth are cut with what's in them.
    #[test]
    fn shadow_roots_are_cleaned_as_the_document_and_cut_past_their_depth() {
        let inside = |root: u32, at: u32| {
            serde_json::json!([
                { "i": at, "p": root, "n": "style" }, { "i": at + 1, "p": at, "x": "@import url(https://evil.example/a.css); .card{padding:4px}" },
                { "i": at + 2, "p": root, "n": "div", "a": { "class": "card", "onclick": "steal()" } },
                { "i": at + 3, "p": at + 2, "n": "script" }, { "i": at + 4, "p": at + 3, "x": "steal()" },
                { "i": at + 5, "p": at + 2, "n": "a", "a": { "href": "javascript:steal()" } },
                { "i": at + 6, "p": at + 2, "x": "words" },
            ])
        };
        let mut nodes = vec![
            serde_json::json!({ "i": 1, "p": 0, "n": "html" }),
            serde_json::json!({ "i": 2, "p": 1, "n": "body" }),
            serde_json::json!({ "i": 3, "p": 2, "n": "x-card", "a": { "data-roll-mask": "" } }),
            serde_json::json!({ "i": 4, "p": 3, "r": 1 }),
        ];
        nodes.extend(inside(4, 10).as_array().unwrap().iter().cloned());
        // Shadow roots one inside another, one more than kept.
        let (mut host, mut id) = (2u32, 100u32);
        for depth in 1..=super::MAX_SHADOW_DEPTH as u32 + 1 {
            nodes.push(serde_json::json!({ "i": id, "p": host, "n": "div" }));
            nodes.push(serde_json::json!({ "i": id + 1, "p": id, "r": 1 }));
            nodes.push(serde_json::json!({ "i": id + 2, "p": id + 1, "x": format!("depth {depth};") }));
            (host, id) = (id + 3, id + 3);
            nodes.push(serde_json::json!({ "i": host, "p": id - 2, "n": "span" }));
            id += 1;
        }
        let mut later = vec![serde_json::json!({ "i": 50, "p": 2, "n": "x-late" }), serde_json::json!({ "i": 51, "p": 50, "r": 1 })];
        later.extend(inside(51, 60).as_array().unwrap().iter().cloned());
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": nodes },
            { "k": "mut", "t": 5, "add": later, "attr": [[51, "onclick", "steal()"], [62, "onmouseover", "steal()"]] },
        ] });
        let out = super::clean(rec.to_string().as_bytes(), None, &[], true).unwrap();
        for gone in ["script", "steal", "onclick", "onmouseover", "@import", "evil.example", "javascript", "depth 17;"] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let roots = |e: &serde_json::Value, key: &str| e[key].as_array().unwrap().iter().filter(|n| n["r"] == 1).count();
        assert_eq!(roots(&v["events"][0], "nodes"), 1 + super::MAX_SHADOW_DEPTH as usize, "{out}");
        assert_eq!(roots(&v["events"][1], "add"), 1, "{out}");
        for kept in [".card{padding:4px}", "•••••", "words", "depth 16;"] {
            assert!(out.contains(kept), "{kept} not in {out}");
        }
    }

    /// A sheet many shadow roots adopt is one `<style>` with its text and empty ones that name it:
    /// a name is kept only on a `<style>` and only for a `<style>` already kept that has its own
    /// text, never set later, and not past what the player may copy.
    #[test]
    fn a_shared_sheets_copies_name_only_a_kept_style() {
        let big = ".a{color:red}".repeat(47_000);
        let mut nodes = vec![
            serde_json::json!({ "i": 1, "p": 0, "n": "html" }),
            serde_json::json!({ "i": 2, "p": 1, "n": "body" }),
            serde_json::json!({ "i": 3, "p": 2, "n": "div" }),
            serde_json::json!({ "i": 4, "p": 3, "r": 1 }),
            serde_json::json!({ "i": 5, "p": 4, "n": "style", "a": { "data-roll-adopted": "" } }),
            serde_json::json!({ "i": 6, "p": 5, "x": ".lit{margin:0}" }),
            // An element in a `<style>` holds no stylesheet: never kept, so never copied as one.
            serde_json::json!({ "i": 8, "p": 5, "n": "b" }),
            serde_json::json!({ "i": 9, "p": 8, "x": "@import url(https://evil.example/x.css);" }),
            serde_json::json!({ "i": 7, "p": 4, "n": "span" }),
            // Each names something that isn't a kept `<style>` with text of its own.
            serde_json::json!({ "i": 10, "p": 4, "n": "style", "a": { "data-roll-same": "5" } }),
            serde_json::json!({ "i": 11, "p": 4, "n": "style", "a": { "data-roll-same": "7" } }),
            serde_json::json!({ "i": 12, "p": 4, "n": "style", "a": { "data-roll-same": "6" } }),
            serde_json::json!({ "i": 13, "p": 4, "n": "style", "a": { "data-roll-same": "99" } }),
            serde_json::json!({ "i": 14, "p": 4, "n": "style", "a": { "data-roll-same": "10" } }),
            serde_json::json!({ "i": 15, "p": 4, "n": "style", "a": { "data-roll-same": "15" } }),
            serde_json::json!({ "i": 16, "p": 4, "n": "span", "a": { "data-roll-same": "5" } }),
            serde_json::json!({ "i": 17, "p": 4, "n": "style", "a": { "data-roll-same": "20" } }),
            serde_json::json!({ "i": 20, "p": 4, "n": "style" }),
            serde_json::json!({ "i": 21, "p": 20, "x": big }),
        ];
        // A 600 KiB sheet copied 60 times passes what the player may copy: the last ones are plain.
        nodes.extend((0..60).map(|k| serde_json::json!({ "i": 100 + k, "p": 4, "n": "style", "a": { "data-roll-same": "20" } })));
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": nodes },
            { "k": "mut", "t": 5, "attr": [[7, "data-roll-same", "5"], [10, "data-roll-same", "20"]] },
        ] });
        let out: serde_json::Value = serde_json::from_str(&super::clean(rec.to_string().as_bytes(), None, &[], true).unwrap()).unwrap();
        let named: Vec<(u64, &str)> = out["events"][0]["nodes"].as_array().unwrap().iter().filter_map(|n| Some((n["i"].as_u64()?, n["a"]["data-roll-same"].as_str()?))).collect();
        assert_eq!(&named[..1], &[(10, "5")], "{named:?}");
        assert!(named[1..].iter().all(|&(i, of)| (100..160).contains(&i) && of == "20"), "{named:?}");
        let len = |id: u64| out["events"][0]["nodes"].as_array().unwrap().iter().find(|n| n["i"] == id).unwrap()["x"].as_str().unwrap().len();
        assert_eq!(named.len() - 1, (super::MAX_COPIED - len(6)) / len(21), "{named:?}");
        assert!(out["events"][1].get("attr").is_none(), "{}", out["events"][1]);
        assert!(!out.to_string().contains("evil.example"), "an element's text in a <style> is left out");
    }

    /// A same-origin frame's document is a node of its own under its `<iframe>`, cleaned as the
    /// page is (no script, no handler), masked when its frame is, in the snapshot and in one sent
    /// when the frame loads another; one under anything but an `<iframe>`, or with anything of its
    /// own, is left out with what's in it.
    #[test]
    fn a_frames_document_is_cleaned_as_the_page_and_masked_with_its_frame() {
        let inside = |doc: u32, at: u32, words: &str| {
            serde_json::json!([
                { "i": at, "p": doc, "n": "html" }, { "i": at + 1, "p": at, "n": "body", "a": { "onload": "steal()" } },
                { "i": at + 2, "p": at + 1, "n": "script" }, { "i": at + 3, "p": at + 2, "x": "steal()" },
                { "i": at + 4, "p": at + 1, "n": "p" }, { "i": at + 5, "p": at + 4, "x": words },
            ])
        };
        let mut nodes = vec![
            serde_json::json!({ "i": 1, "p": 0, "n": "html" }),
            serde_json::json!({ "i": 2, "p": 1, "n": "body" }),
            serde_json::json!({ "i": 3, "p": 2, "n": "iframe", "a": { "src": "/chart" } }),
            serde_json::json!({ "i": 4, "p": 3, "d": 1 }),
            serde_json::json!({ "i": 5, "p": 2, "n": "iframe", "a": { "data-roll-mask": "" } }),
            serde_json::json!({ "i": 6, "p": 5, "d": 1 }),
            serde_json::json!({ "i": 7, "p": 2, "n": "div" }),
            serde_json::json!({ "i": 8, "p": 7, "d": 1 }),
            serde_json::json!({ "i": 9, "p": 2, "n": "iframe" }),
            serde_json::json!({ "i": 10, "p": 9, "d": 1, "n": "html" }),
            serde_json::json!({ "i": 11, "p": 9, "d": 1, "r": 1 }),
        ];
        for (doc, at, words) in [(4, 20, "framed words"), (6, 30, "masked words"), (8, 40, "not a frame's"), (10, 50, "own name"), (11, 60, "both kinds")] {
            nodes.extend(inside(doc, at, words).as_array().unwrap().iter().cloned());
        }
        let mut later = vec![serde_json::json!({ "i": 70, "p": 3, "d": 1 })];
        later.extend(inside(70, 71, "loaded later").as_array().unwrap().iter().cloned());
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 10, "events": [
            { "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": nodes },
            { "k": "mut", "t": 5, "rm": [4], "add": later, "attr": [[70, "onclick", "steal()"]] },
        ] });
        let out = super::clean(rec.to_string().as_bytes(), None, &[], true).unwrap();
        for gone in ["script", "steal", "onload", "onclick", "masked words", "not a frame's", "own name", "both kinds"] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        for kept in ["framed words", "loaded later", "•••••• •••••"] {
            assert!(out.contains(kept), "{kept} not in {out}");
        }
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let docs = |e: &serde_json::Value, key: &str| e[key].as_array().unwrap().iter().filter(|n| n["d"] == 1).map(|n| n["i"].as_u64().unwrap()).collect::<Vec<_>>();
        assert_eq!(docs(&v["events"][0], "nodes"), [4, 6], "{out}");
        assert_eq!(docs(&v["events"][1], "add"), [70], "{out}");
    }

    /// A canvas's pixels are kept as small pictures only: a `data:` PNG, JPEG or WebP in base64,
    /// of a canvas kept outside a masked region, each and all of them within their caps.
    #[test]
    fn a_canvas_keeps_only_bounded_pictures_outside_masked_regions() {
        let pic = |kind: &str, len: usize| format!("data:image/{kind};base64,{}", "A".repeat(len));
        let canvas = |t: u64, id: u32, d: String| serde_json::json!({ "k": "canvas", "t": t, "id": id, "d": d });
        let mut events = vec![
            serde_json::json!({ "k": "snap", "t": 0, "w": 800, "h": 600, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" },
                { "i": 3, "p": 2, "n": "canvas" },
                { "i": 4, "p": 2, "n": "div", "a": { "data-roll-mask": "" } }, { "i": 5, "p": 4, "n": "canvas" },
                { "i": 6, "p": 2, "n": "img" },
            ] }),
            canvas(1, 3, pic("webp", 100)),
            canvas(2, 3, pic("png", 100)),
            canvas(3, 3, pic("jpeg", 100)),
            // A masked region's, something not a canvas's, one nobody named.
            canvas(4, 5, pic("webp", 101)),
            canvas(5, 6, pic("webp", 102)),
            canvas(6, 99, pic("webp", 103)),
            // Not a picture the player draws, or not only one.
            canvas(7, 3, pic("svg+xml", 104)),
            canvas(8, 3, "data:text/html;base64,PHNjcmlwdD4=".into()),
            canvas(9, 3, format!("{}\")}}", pic("png", 105))),
            canvas(10, 3, format!("{}===", pic("png", 106))),
            canvas(11, 3, "https://web.preview.example/chart.png".into()),
            // Too big alone.
            canvas(12, 3, pic("webp", super::CANVAS_FRAME_MAX)),
        ];
        // Past what a recording keeps of them in all: the last ones go.
        let each = 60 << 10;
        events.extend((0..12).map(|k| canvas(20 + k, 3, pic("jpeg", each))));
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 40, "events": events });
        let out: serde_json::Value = serde_json::from_str(&super::clean(rec.to_string().as_bytes(), None, &[], true).unwrap()).unwrap();
        let kept: Vec<u64> = out["events"].as_array().unwrap().iter().filter(|e| e["k"] == "canvas").map(|e| e["t"].as_u64().unwrap()).collect();
        let fit = (super::MAX_CANVAS_BYTES - pic("webp", 100).len() - pic("png", 100).len() - pic("jpeg", 100).len()) / pic("jpeg", each).len();
        let mut want = vec![1, 2, 3];
        want.extend((0..fit as u64).map(|k| 20 + k));
        assert_eq!(kept, want);
    }

    /// A kept session's error or console line holding one of the preview's values past where a
    /// note's line is cut (a token after 188 characters of words) has it masked whole before the
    /// cut: no part of it is left at the line's end.
    #[test]
    fn a_value_past_a_lines_cut_leaves_no_part_of_itself() {
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{}.sig", "x7Q".repeat(100));
        let words = format!("auth failed for {}", "a".repeat(172));
        let line = format!("{words} {jwt}");
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 100, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] },
            { "k": "error", "t": 10, "m": line },
            { "k": "console", "t": 20, "l": "error", "m": line },
        ] });
        let json = super::clean(rec.to_string().as_bytes(), None, &[], false).unwrap();
        let kept: serde_json::Value = serde_json::from_str(&super::session_log(&json, Some(std::slice::from_ref(&jwt)), &Default::default())).unwrap();
        let lines: Vec<&str> = kept["events"].as_array().unwrap().iter().filter_map(|e| e["m"].as_str()).collect();
        assert_eq!(lines.len(), 2, "{kept}");
        for m in lines {
            assert!(m.chars().count() <= crate::notes::PAGE_LINE_CHARS && m.starts_with(&words), "{m}");
            assert!(!m.contains("eyJhbGciOi"), "a part of the token is left: {m}");
        }
    }

    /// A long session's later clicks are filtered on as its first ones are: past the most a
    /// summary keeps, it keeps the ones its person did first and the ones they did last.
    #[test]
    fn a_long_sessions_last_clicks_are_still_filtered_on() {
        let mut events = vec![serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] })];
        events.extend((0..super::DID_CLICKS + 20).map(|n| serde_json::json!({ "k": "click", "t": 10 + n, "x": 1, "y": 1, "sel": format!("#b{n}") })));
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": events });
        let log = super::log_summary(&super::clean(rec.to_string().as_bytes(), None, &[], false).unwrap());
        let clicked = |n: usize| super::reached(&log, &[super::Step::parse(&format!("click:#b{n}")).unwrap()]) == 1;
        assert_eq!(log.did.iter().filter(|d| d.k == "click").count(), super::DID_CLICKS);
        assert!(clicked(0) && clicked(super::DID_CLICKS + 19), "its first and its last");
    }

    /// A funnel of what people did (`did`, then more `then`s): how many of its steps a session
    /// did in order, read from its summary's first and last time of each thing. "A then B" is the
    /// first A at or before the last B; past two steps a step is placed only where the summary
    /// proves it, so a session whose steps came out of order is never counted as reaching them.
    #[test]
    fn a_funnel_counts_only_steps_done_in_order() {
        let did = |k: &str, v: &str, first: u64, last: u64| super::Did { k: k.into(), v: v.into(), first, last };
        let step = |s: &str| super::Step::parse(s).unwrap();
        // Visited /cart at 0 and at 10, clicked #pay at 1, errored at 5.
        let log = super::LogSummary { did: vec![did("visit", "/cart", 0, 10), did("click", "#pay", 1, 1), did("error", "", 5, 5)], ..Default::default() };
        let reached = |steps: &[&str]| super::reached(&log, &steps.iter().map(|s| step(s)).collect::<Vec<_>>());
        assert_eq!(reached(&["visit:/cart", "click:#pay", "error"]), 3);
        assert_eq!(reached(&["click:#pay", "visit:/cart", "error"]), 2, "/cart again after #pay, then no error after 10");
        assert_eq!(reached(&["error", "click:#pay"]), 1, "#pay was before the error");
        assert_eq!(reached(&["click:#pay", "visit:/cart"]), 2, "two steps: the first #pay at or before the last /cart");
        assert_eq!(reached(&["status:500", "error"]), 0);
    }

    /// A kept session's summary holds its console lines' words for a search: as the kept
    /// recording has them (masked with the preview's values), each once, the newest kept within
    /// its bytes; a session kept without its masks holds none.
    #[test]
    fn a_sessions_summary_holds_its_masked_console_lines_within_its_bytes() {
        let mut events = vec![serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] })];
        // As many as a recording keeps, more bytes than a summary holds: 48 long lines, then the
        // same warning twice.
        events.extend((0..super::LOG_CONSOLE - 2).map(|n| serde_json::json!({ "k": "console", "t": 10 + n, "l": "error", "m": format!("line {n} {}", "x".repeat(190)) })));
        for t in [90, 100] {
            events.push(serde_json::json!({ "k": "console", "t": t, "l": "warn", "m": "token sk_live_42 expired" }));
        }
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": events });
        let json = super::clean(rec.to_string().as_bytes(), None, &[], false).unwrap();
        let log = super::log_summary(&super::session_log(&json, Some(&["sk_live_42".to_string()]), &Default::default()));
        let bytes: usize = log.console_lines.iter().map(String::len).sum();
        assert!(bytes <= super::SUMMARY_CONSOLE_BYTES && log.console_lines.len() < super::LOG_CONSOLE, "within its bytes: {} lines, {bytes} bytes", log.console_lines.len());
        assert_eq!(log.console_lines.last().map(String::as_str), Some("token *** expired"), "the newest kept, masked, once");
        assert!(log.console_lines.iter().all(|l| !l.contains("sk_live_42")) && log.console_lines.iter().filter(|l| l.starts_with("token")).count() == 1, "{:?}", log.console_lines);
        assert!(log.console_lines.iter().any(|l| l.starts_with(&format!("line {} ", super::LOG_CONSOLE - 3))) && !log.console_lines.iter().any(|l| l.starts_with("line 0 ")), "the oldest go first");
        assert!(super::log_summary(&super::session_log(&json, None, &Default::default())).console_lines.is_empty(), "none without its masks");
    }

    /// What a page's browser timed is untrusted: a kept recording has each request's URL reduced
    /// (its own origin's to its path, another host's to its parsed origin and path, never a query,
    /// a fragment or a password; no other scheme), its numbers within reason, its phases inside it
    /// and none made up, the newest within the count, and says how many went; a kept session's
    /// paths are masked with the preview's values.
    #[test]
    fn a_recordings_timed_requests_are_cleaned_and_capped() {
        let res = |t: u64, u: &str| serde_json::json!({ "k": "res", "t": t, "ms": 40, "u": u, "i": "fetch" });
        let mut events = vec![
            serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] }),
            serde_json::json!({ "k": "res", "t": 1, "ms": 999_999_999, "u": "https://app.test/api/items/sk_live_9?token=sk_live_9#top", "i": "<script>", "s": 999, "z": u64::MAX, "p": [[0, 0], [0, 0], [0, 0], [0, 0], [5, 50], [999_999_999_999u64, 7]] }),
            serde_json::json!({ "k": "res", "t": 2, "ms": 30, "u": "https://ada:hunter2@CDN.Example.com:8443/lib/sk_live_9.js?v=1#x", "i": "script", "s": 200, "z": 1234, "p": [[0, 0], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0]] }),
            res(3, "javascript:alert(1)"),
            res(4, "data:text/plain,hi"),
            res(5, "https://"),
            res(2_000, "/after/the/moment"),
        ];
        let over = 50;
        events.extend((0..super::LOG_RESOURCES + over).map(|n| res(10 + n as u64, &format!("/api/n/{n}?q=1"))));
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "res_dropped": 7, "events": events });
        let json = super::clean(rec.to_string().as_bytes(), Some("https://app.test"), &[], false).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let timed: Vec<&serde_json::Value> = v["events"].as_array().unwrap().iter().filter(|e| e["k"] == "res").collect();
        assert_eq!(timed.len(), super::LOG_RESOURCES, "the newest within the count");
        assert_eq!(timed.last().unwrap()["u"], format!("/api/n/{}", super::LOG_RESOURCES + over - 1), "its own origin's as a path, no query");
        assert!(timed.iter().map(|e| e.to_string().len() + 1).sum::<usize>() <= super::RESOURCE_BYTES);
        // 7 the recorder dropped, and past the count the 2 cleaned ones and the oldest 50.
        assert_eq!(v["res_dropped"], 7 + over + 2, "says how many went");
        assert!(!json.contains("javascript") && !json.contains("data:text") && !json.contains("/after/the/moment"), "{json}");

        // Within the count, the two cleaned ones as they're kept.
        let mut few = rec.clone();
        few["events"].as_array_mut().unwrap().truncate(7);
        let json = super::clean(few.to_string().as_bytes(), Some("https://app.test"), &[], false).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let timed: Vec<&serde_json::Value> = v["events"].as_array().unwrap().iter().filter(|e| e["k"] == "res").collect();
        assert_eq!(timed.len(), 2, "{json}");
        assert_eq!(*timed[0], serde_json::json!({ "k": "res", "t": 1, "ms": super::RESOURCE_MS_MAX, "u": "/api/items/sk_live_9", "i": "other", "p": [[0, 0], [0, 0], [0, 0], [0, 0], [5, 50], [super::RESOURCE_MS_MAX, 0]] }), "numbers within reason, phases inside it");
        assert_eq!(*timed[1], serde_json::json!({ "k": "res", "t": 2, "ms": 30, "u": "https://cdn.example.com:8443/lib/sk_live_9.js", "i": "script", "s": 200, "z": 1234 }), "another host by its origin, no phases made up");
        assert!(!json.contains("hunter2") && !json.contains("token") && !json.contains("v=1"), "{json}");

        // Kept as a session's: masked with the preview's values; without them, none.
        let kept = super::session_log(&json, Some(&["sk_live_9".to_string()]), &Default::default());
        assert!(kept.contains(r#""u":"/api/items/***""#) && kept.contains(r#""u":"https://cdn.example.com:8443/lib/***.js""#), "{kept}");
        assert!(!super::session_log(&json, None, &Default::default()).contains(r#""k":"res""#));
    }

    /// A request roll's proxy answered and its page's browser timed shows once: roll's line with
    /// the browser's timing and phases. One it can't be (another method, another host's) shows as
    /// the browser timed it, beside it.
    #[test]
    fn a_request_the_browser_timed_joins_rolls_line_of_it() {
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] },
            { "k": "res", "t": 385, "ms": 50, "u": "/api/pay", "i": "img" },
            { "k": "res", "t": 390, "ms": 120, "u": "/api/items", "i": "fetch", "z": 900, "p": [[0, 0], [2, 3], [5, 10], [8, 7], [20, 80], [100, 20]] },
            { "k": "res", "t": 396, "ms": 50, "u": "https://cdn.test/api/items", "i": "fetch" },
        ] });
        let json = super::clean(rec.to_string().as_bytes(), None, &[], false).unwrap();
        // Both sent 600 ms before the upload came, at 400 on the recording's clock.
        let line = |method: &str, path: &str| crate::RequestLine { at: 9_500, service: "web".into(), method: method.into(), path: path.into(), status: 200, ms: 100, trace: None, id: None };
        let kept: serde_json::Value = serde_json::from_str(&super::session_log(&json, Some(&[][..]), &super::Proxied { own: vec![line("GET", "/api/items"), line("POST", "/api/pay")], received: 10_000, service: "web".into(), ..Default::default() })).unwrap();
        let of = |k: &str| kept["events"].as_array().unwrap().iter().filter(|e| e["k"] == k).cloned().collect::<Vec<_>>();
        let reqs = of("req");
        assert_eq!(reqs.len(), 2, "{kept}");
        let items = reqs.iter().find(|r| r["path"] == "/api/items").unwrap();
        assert_eq!((&items["t"], &items["ms"], &items["status"], &items["z"]), (&390.into(), &120.into(), &200.into(), &900.into()), "{items}");
        assert_eq!(items["p"][4], serde_json::json!([20, 80]), "{items}");
        let res: Vec<String> = of("res").iter().map(|r| r["u"].as_str().unwrap().to_string()).collect();
        assert_eq!(res, ["/api/pay", "https://cdn.test/api/items"], "a GET isn't roll's POST, another host's isn't roll's");
    }

    /// A request the browser names by its line's id (its answer's `Server-Timing`) joins that line
    /// whatever their times: a phone's slow upload puts roll's lines far out, and a neighbour of
    /// the same path that times would pick never takes its place. A request to the preview's other
    /// service joins that service's line (which has no visit of its own) and shows as that
    /// service's; one of the preview's other lines the page doesn't name isn't kept, nor an id
    /// roll has no line of.
    #[test]
    fn a_request_named_by_its_line_id_joins_it_whatever_the_time() {
        let (ok, failed, api, unknown) = ("0123456789abcdef", "fedcba9876543210", "00112233445566aa", "aaaaaaaaaaaaaaaa");
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] },
            { "k": "res", "t": 300, "ms": 60, "u": "/api/items", "i": "fetch", "r": failed },
            { "k": "res", "t": 700, "ms": 50, "u": "/api/items", "i": "fetch", "r": ok },
            { "k": "res", "t": 800, "ms": 40, "u": "https://api-pr1.preview.test/v1/me", "i": "fetch", "r": api, "p": [[0, 0], [0, 0], [0, 0], [0, 0], [5, 25], [30, 10]] },
            { "k": "res", "t": 850, "ms": 10, "u": "/api/other", "i": "fetch", "r": unknown },
        ] });
        let json = super::clean(rec.to_string().as_bytes(), Some("https://web-pr1.preview.test"), &["https://api-pr1.preview.test".to_string()], false).unwrap();
        let line = |id: &str, service: &str, path: &str, status: u16, at: i64| crate::RequestLine { at, service: service.into(), method: "GET".into(), path: path.into(), status, ms: 50, trace: None, id: Some(id.into()) };
        // The upload's trip puts roll's clock out: by time, the 500 (sent at 8,650) would sit at
        // 750, beside the 200's browser timing, and the 200 (sent at 8,250) at 350, beside the 500's.
        let proxied = super::Proxied {
            own: vec![line(ok, "web", "/api/items", 200, 8_300), line(failed, "web", "/api/items", 500, 8_700)],
            named: vec![line(api, "api", "/v1/me", 401, 8_900), line("1111111111111111", "api", "/v1/admin", 200, 8_950)],
            received: 8_900,
            service: "web".into(),
            origins: vec![("web".into(), "https://web-pr1.preview.test".into()), ("api".into(), "https://api-pr1.preview.test".into())],
        };
        let kept: serde_json::Value = serde_json::from_str(&super::session_log(&json, Some(&[][..]), &proxied)).unwrap();
        let of = |k: &str| kept["events"].as_array().unwrap().iter().filter(|e| e["k"] == k).cloned().collect::<Vec<_>>();
        let reqs: Vec<_> = of("req").iter().map(|r| (r["t"].as_u64().unwrap(), r["status"].as_u64().unwrap(), r["path"].as_str().unwrap().to_string(), r["sv"].as_str().unwrap_or("").to_string())).collect();
        assert_eq!(reqs, [(300, 500, "/api/items".to_string(), String::new()), (700, 200, "/api/items".into(), String::new()), (800, 401, "/v1/me".into(), "api".into())], "{kept}");
        assert_eq!(of("req")[2]["p"][4], serde_json::json!([5, 25]), "the sibling's phases, its Timing-Allow-Origin read");
        let res = of("res");
        assert_eq!(res.len(), 1, "{kept}");
        assert_eq!((&res[0]["u"], res[0].get("r")), (&"/api/other".into(), None), "an id roll has no line of joins nothing, and isn't kept");
        assert!(!kept.to_string().contains("/v1/admin"), "a line the page doesn't name isn't its: {kept}");
    }

    /// Which of another host's path segments are masked: tokens in their encodings and signers'
    /// shapes are, ordinary paths (slugs, BEM-named sprites, minified file names) stay whole. The
    /// recorder (`recorder.js`) masks the same, where `node` is here to ask.
    #[test]
    fn credential_masking_examples() {
        const TABLE: &[(&str, &str)] = &[
            // Masked.
            ("/image/upload/s--SIG--/p.jpg", "/image/upload/…/p.jpg"),
            ("/u/abc--Xy9Z--.jpg", "/u/….jpg"),
            ("/verify/eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZGEifQ.SflKxwRJSMeKKF2QT4fwpM", "/verify/…"),
            ("/s/eyJ1c2VyIjoiYWRhIn0.Z1vT9A.n3cKqv8xY0dWk2LmP4rS7tU", "/s/…"),
            ("/files/QUJD%2BREVG%2FR0hJSktM%3D%3D/x", "/files/…/x"),
            ("/confirm/ada:1r5XyZ:Vb4m1c4K3pX9qRsT7uVwXy2zAb", "/confirm/…"),
            ("/a/a1B2c3D4e5F6g7H8i9J0.png", "/a/….png"),
            ("/t/k3j4h5g6f7d8s9a0q1w2e3r4t5y6u7i8o9", "/t/…"),
            ("/u/9f86d081884c7d65/x", "/u/…/x"),
            // Kept.
            ("/blog/2024-year-in-review", "/blog/2024-year-in-review"),
            ("/blog/2024-the-year-in-review-of-our-company-history", "/blog/2024-the-year-in-review-of-our-company-history"),
            ("/img/icons--sprite.svg", "/img/icons--sprite.svg"),
            ("/css/button--primary/x", "/css/button--primary/x"),
            ("/js/react-dom.production.min.js", "/js/react-dom.production.min.js"),
            ("/private/user-123.jpg", "/private/user-123.jpg"),
            ("/docs/getting-started-with-react/v2", "/docs/getting-started-with-react/v2"),
        ];
        for (path, kept) in TABLE {
            assert_eq!(super::without_credentials(path), *kept, "{path}");
        }
        // The recorder's own copy of the rule, where node runs.
        let js = include_str!("recorder.js");
        let (from, to) = (js.find("  // credentials: from").unwrap(), js.find("  // credentials: to").unwrap());
        let paths = serde_json::to_string(&TABLE.iter().map(|(p, _)| p).collect::<Vec<_>>()).unwrap();
        let script = format!("{}\nprocess.stdout.write(JSON.stringify({paths}.map(withoutCredentials)));", &js[from..to]);
        let Ok(out) = std::process::Command::new("node").args(["-e", &script]).output() else { return eprintln!("skipping the recorder's half: no node") };
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let got: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(got, TABLE.iter().map(|(_, k)| k.to_string()).collect::<Vec<_>>(), "recorder.js");
    }

    /// Another host's path is kept with every segment that looks like a credential as `…` (an
    /// image CDN's signature, a magic link's token, a long hex or base64 id), the last one's
    /// extension kept; the preview's own hosts' paths, and words and slugs, stay as they were.
    #[test]
    fn another_hosts_credential_looking_segments_are_masked() {
        let res = |t: u64, u: &str| serde_json::json!({ "k": "res", "t": t, "ms": 10, "u": u, "i": "img" });
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZGEifQ.SflKxwRJSMeKKF2QT4fwpM";
        let rec = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] },
            res(1, "https://res.cloudinary.com/acct/image/upload/s--SIG--/private/user-123.jpg"),
            res(2, &format!("https://auth.example/verify/{jwt}")),
            res(3, "https://cdn.example/u/9f86d081884c7d65/avatar/a1B2c3D4e5F6g7H8i9J0.png"),
            res(4, "https://cdn.example/files/QUJDREVGR0hJSktMTU5PUFFSUw==/getting-started-with-react/v2"),
            res(5, "https://cdn.example/a/…/rest"),
            res(6, "https://api.app.test/v1/9f86d081884c7d65/items"),
            res(7, "/own/9f86d081884c7d65"),
        ] });
        let json = super::clean(rec.to_string().as_bytes(), Some("https://app.test"), &["https://api.app.test".to_string()], false).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let kept: Vec<&str> = v["events"].as_array().unwrap().iter().filter(|e| e["k"] == "res").map(|e| e["u"].as_str().unwrap()).collect();
        assert_eq!(
            kept,
            [
                "https://res.cloudinary.com/acct/image/upload/…/private/user-123.jpg",
                "https://auth.example/verify/…",
                "https://cdn.example/u/…/avatar/….png",
                "https://cdn.example/files/…/getting-started-with-react/v2",
                "https://cdn.example/a/…/rest",
                "https://api.app.test/v1/9f86d081884c7d65/items",
                "/own/9f86d081884c7d65",
            ],
            "{json}"
        );
    }
}
