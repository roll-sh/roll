//! A run's whole output (docs/code/ci-runs.md, "Logs"): masked as it comes, written to object
//! storage in chunks while the run goes so a reader can follow it, and cut at a hard cap, said
//! where it's cut.
//!
//! - **Keys.** `code/<repo id>/ci/runs/<number>/<chunk>`: chunk `i` holds bytes
//!   `[i × CHUNK, (i + 1) × CHUNK)` of the masked log. The last chunk is written again as it grows,
//!   so a byte offset names its chunk without an index. They sit under the repo's prefix, which
//!   code-store removes with the repo.
//! - **Masking.** Every byte goes through one [`Masker`] before it's kept, shown or sent: the
//!   check's secret values, line by line (trimmed), and their base64 and percent-encoded forms;
//!   every match is found, overlapping ones too, and overlapping matches are masked as one span.
//!   The stream holds back its last raw bytes (the longest pattern but one, and back to the start
//!   of a span reaching into them) until more output, or the end, settles them, so what's kept is
//!   byte for byte what masking the whole output at once would give; each piece is scanned once,
//!   with the look-back before it, and what's held is bounded ([`Scan`]).
//! - **The cap** applies to masked output: a value straddling it was masked before the cut, so
//!   no part of it is kept.
//! - **Durable bytes.** A reader is given only bytes already in object storage
//!   ([`LogProgress::bytes`]); the owner node's live registry says how many while the run goes,
//!   the run's record once it ended.

use crate::Code;
use aho_corasick::{AhoCorasick, MatchKind};
use bytes::Bytes;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::warn;

/// Bytes per log object.
pub const CHUNK: u64 = 256 << 10;
/// How often a running log is written out (and sooner once a chunk's worth waits).
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// What replaces a secret value.
const MASK: &[u8] = b"***";
/// Values shorter than this aren't masked: they would mask ordinary words.
const MIN_SECRET: usize = 6;
/// Raw output taken past the cap: enough for the masker to see a value straddling it whole.
const PAST_CAP: u64 = 64 << 10;
/// Tries at writing out the end of a log before it's said to be incomplete.
const LAST_TRIES: u32 = 5;
/// What `encodeURIComponent` (and most URL encoders of a value) escape.
const COMPONENT: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

pub fn log_prefix(repo_id: &str, number: i64) -> String {
    format!("code/{repo_id}/ci/runs/{number}/")
}

fn chunk_key(repo_id: &str, number: i64, i: u64) -> String {
    format!("{}{i:06}", log_prefix(repo_id, number))
}

/// The marker a cut log ends with.
pub fn cut_marker(cap: u64) -> String {
    format!("\n[roll: the log was cut here, at its cap of {} MiB; the job went on, and the end of its output is in the run's summary]\n", cap >> 20)
}

/// The marker a log ends with when the job's output went on past what roll could keep of it.
pub fn short_marker(why: &str) -> String {
    format!("\n[roll: the log stops short here: {why}]\n")
}

/// The base64 characters of `value` that don't depend on what's around it, wherever it starts
/// in a 3-byte group (`k` bytes in): a value encoded inside a longer text (an `Authorization:
/// Basic` header) is still found.
fn base64_forms(value: &[u8]) -> Vec<Vec<u8>> {
    use base64::Engine;
    let mut out = Vec::new();
    for k in 0..3usize {
        let mut s = vec![0u8; k];
        s.extend_from_slice(value);
        let enc = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&s);
        let first = (8 * k).div_ceil(6);
        let last = 8 * s.len() / 6;
        if last > first && last - first >= 8 {
            let stable = enc.as_bytes()[first..last].to_vec();
            let url: Vec<u8> = stable.iter().map(|b| match b {
                b'+' => b'-',
                b'/' => b'_',
                b => *b,
            }).collect();
            if url != stable {
                out.push(url);
            }
            out.push(stable);
        }
    }
    out
}

/// The most values a check's environment may hold, the longest one, and all of them together,
/// for roll to mask its output: past any of them the run is refused as its spec's
/// ([`too_many_to_mask`], checked by the runner before the job starts), never run unmasked. They
/// bound the automaton (its patterns are about twelve times the values' bytes: each line, the
/// percent-encoded form and six base64 forms) and the stream's look-back (the longest pattern).
pub const MAX_VALUES: usize = 500;
pub const MAX_VALUE_BYTES: usize = 16 << 10;
pub const MAX_VALUES_BYTES: usize = 64 << 10;

/// What a log or a text holds instead, when its values are past the limits and nothing could
/// be masked.
const WITHHELD: &[u8] = b"[roll: withheld: the check's secret values are more or longer than roll can mask]";

/// Why roll can't mask these values, when it can't.
pub fn too_many_to_mask(values: &[String]) -> Option<String> {
    if values.len() > MAX_VALUES {
        return Some(format!("its secrets environment has {} values: roll masks at most {MAX_VALUES} in a check's output", values.len()));
    }
    if values.iter().any(|v| v.len() > MAX_VALUE_BYTES) {
        return Some(format!("a value in its secrets environment is longer than {} KiB: roll masks values up to that in a check's output", MAX_VALUE_BYTES >> 10));
    }
    let total: usize = values.iter().map(String::len).sum();
    if total > MAX_VALUES_BYTES {
        return Some(format!("its secrets environment's values add up to more than {} KiB: roll masks up to that in a check's output", MAX_VALUES_BYTES >> 10));
    }
    None
}

/// A check's secret values as patterns. Every match is found, overlapping ones too, and
/// overlapping matches are masked as one span: `abcdefgh` and `efghijklmn` in `abcdefghijklmn`
/// leave nothing of either.
pub struct Matcher {
    /// `None`: the values are past the limits, and everything is withheld.
    ac: Option<AhoCorasick>,
    patterns: Vec<Vec<u8>>,
    /// The longest pattern's length.
    max: usize,
}

impl Matcher {
    /// `None` when no value is long enough to mask. Values past the limits give a matcher that
    /// withholds everything.
    pub fn new(values: &[String]) -> Option<Arc<Matcher>> {
        let withhold = || Some(Arc::new(Matcher { ac: None, patterns: Vec::new(), max: 1 }));
        if too_many_to_mask(values).is_some() {
            return withhold();
        }
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        for v in values {
            // Each line as it'd be printed trimmed: a trailing space or `\r` in the stored value
            // doesn't keep it unmasked.
            for line in v.lines().map(str::trim).filter(|l| l.len() >= MIN_SECRET) {
                patterns.push(line.as_bytes().to_vec());
            }
            if v.trim().len() >= MIN_SECRET {
                let pct = percent_encoding::utf8_percent_encode(v, COMPONENT).to_string();
                if pct != *v {
                    patterns.push(pct.into_bytes());
                }
                patterns.extend(base64_forms(v.as_bytes()));
            }
        }
        patterns.sort();
        patterns.dedup();
        if patterns.is_empty() {
            return None;
        }
        let Ok(ac) = AhoCorasick::builder().match_kind(MatchKind::Standard).build(&patterns) else { return withhold() };
        let max = patterns.iter().map(Vec::len).max().unwrap_or(1);
        Some(Arc::new(Matcher { ac: Some(ac), patterns, max }))
    }

    /// `data` with every span replaced: the stream's own rule, in one piece.
    pub fn mask_all(&self, data: &[u8]) -> Vec<u8> {
        let mut scan = Scan::default();
        let mut out = Vec::with_capacity(data.len());
        scan.push(self, data, &mut out);
        scan.finish(self, &mut out);
        out
    }

    /// How many leading bytes of `data` are the end of a value (a text cut before it was
    /// masked can start inside one): they go.
    fn partial_start(&self, data: &[u8]) -> usize {
        self.patterns.iter().filter_map(|p| (1..p.len()).rev().find(|&k| data.starts_with(&p[p.len() - k..]))).max().unwrap_or(0)
    }
}

/// A stream's masking state, between pieces. Positions are the stream's raw byte offsets.
///
/// Matches come from the automaton in ascending order of their end, so spans are merged as they
/// come on a stack of open spans: a match pops every open span it overlaps (one starting before
/// its end) and is pushed as their union. A span no later match can reach is given out at once:
/// a later match ends at or after this one, so it starts at `end − max` or after. So the open
/// spans all end within the last `max` bytes: at most `max` of them, one of which may reach far
/// back (a chain of overlapping values), and nothing else is held. Each piece scans only its own
/// bytes plus the `max − 1` before them, keeping only the matches that end in the new bytes (the
/// others were seen): a run's work is linear in what it wrote.
#[derive(Default)]
struct Scan {
    /// Raw bytes taken.
    pos: u64,
    /// Raw bytes accounted for in what was given out.
    given: u64,
    /// The last (longest − 1) raw bytes: a match ending in the next piece starts in them.
    window: Vec<u8>,
    /// Spans not given out yet, disjoint, in order.
    open: Vec<(u64, u64)>,
    /// Bytes scanned, and the most spans open at once (tests check they stay bounded).
    #[cfg(test)]
    scanned: u64,
    #[cfg(test)]
    peak: usize,
}

impl Scan {
    /// Give out the first `n` open spans, and the raw bytes before each.
    fn give(&mut self, n: usize, scan: &[u8], from: u64, out: &mut Vec<u8>) {
        for (s, e) in self.open.drain(..n) {
            if s > self.given {
                out.extend_from_slice(&scan[(self.given - from) as usize..(s - from) as usize]);
            }
            out.extend_from_slice(MASK);
            self.given = e;
        }
    }

    /// Take the next piece and give out what's settled.
    ///
    /// Why it's exact: with `safe` = what's here less the last (longest − 1) bytes, a match not
    /// yet seen ends after what's here, so it starts at `safe` or after. A span ending at `safe`
    /// or before can't grow, and a byte before `safe` in no span never will be in one. Output goes
    /// up to `safe`, or back to the start of the one open span that crosses it. What's given out
    /// is what masking the whole output at once gives.
    fn push(&mut self, m: &Matcher, data: &[u8], out: &mut Vec<u8>) {
        if data.is_empty() {
            return;
        }
        let Some(ac) = &m.ac else {
            self.pos += data.len() as u64;
            return;
        };
        let hold = m.max - 1;
        let from = self.pos - self.window.len() as u64;
        let seen = self.pos;
        let mut scan = std::mem::take(&mut self.window);
        scan.extend_from_slice(data);
        self.pos += data.len() as u64;
        #[cfg(test)]
        {
            self.scanned += scan.len() as u64;
        }
        for hit in ac.find_overlapping_iter(&scan) {
            let (s, e) = (from + hit.start() as u64, from + hit.end() as u64);
            if e <= seen {
                continue;
            }
            let mut start = s;
            while let Some(&(ts, te)) = self.open.last() {
                if s >= te {
                    break;
                }
                start = start.min(ts);
                self.open.pop();
            }
            let reach = e.saturating_sub(m.max as u64);
            let done = self.open.iter().take_while(|(_, te)| *te <= reach).count();
            self.give(done, &scan, from, out);
            self.open.push((start, e));
            #[cfg(test)]
            {
                self.peak = self.peak.max(self.open.len());
            }
        }
        let safe = self.pos.saturating_sub(hold as u64);
        let done = self.open.iter().take_while(|(_, te)| *te <= safe).count();
        self.give(done, &scan, from, out);
        let upto = match self.open.first() {
            Some(&(s, _)) if s < safe => s,
            _ => safe,
        };
        if upto > self.given {
            out.extend_from_slice(&scan[(self.given - from) as usize..(upto - from) as usize]);
            self.given = upto;
        }
        self.window = scan[scan.len().saturating_sub(hold)..].to_vec();
    }

    /// The end of the stream: everything left, settled.
    fn finish(&mut self, m: &Matcher, out: &mut Vec<u8>) {
        if m.ac.is_none() {
            if self.pos > 0 {
                out.extend_from_slice(WITHHELD);
            }
            return;
        }
        let from = self.pos - self.window.len() as u64;
        let window = std::mem::take(&mut self.window);
        let n = self.open.len();
        self.give(n, &window, from, out);
        if self.pos > self.given {
            out.extend_from_slice(&window[(self.given - from) as usize..]);
            self.given = self.pos;
        }
    }
}

/// A stream masked piece by piece, exactly as [`Matcher::mask_all`] would mask it whole.
#[derive(Default)]
pub struct Masker {
    m: Option<Arc<Matcher>>,
    scan: Scan,
}

impl Masker {
    pub fn new(values: &[String]) -> Masker {
        Masker::of(Matcher::new(values))
    }

    fn of(m: Option<Arc<Matcher>>) -> Masker {
        Masker { m, scan: Scan::default() }
    }

    /// The next piece: what can be given out masked now ([`Scan::push`] says why it's exact).
    /// A piece with nothing in it does nothing.
    pub fn push(&mut self, data: &[u8]) -> Vec<u8> {
        let Some(m) = &self.m else { return data.to_vec() };
        let mut out = Vec::with_capacity(data.len());
        self.scan.push(m, data, &mut out);
        out
    }

    /// The end of the stream: whatever was held back, masked.
    pub fn finish(&mut self) -> Vec<u8> {
        let Some(m) = &self.m else { return Vec::new() };
        let mut out = Vec::new();
        self.scan.finish(m, &mut out);
        out
    }

    /// The stream was cut: what was held back goes unseen (it may begin a value).
    fn discard(&mut self) {
        self.scan = Scan::default();
    }
}

/// `text` with every secret value in `values` (and its encoded forms) replaced by `***`: the one
/// masker for a check's summary and its log.
pub fn mask(text: &str, values: &[String]) -> String {
    match Matcher::new(values) {
        Some(m) => String::from_utf8_lossy(&m.mask_all(text.as_bytes())).into_owned(),
        None => text.to_string(),
    }
}

/// [`mask`] for the end of a longer output (a summary's tail): with `cut_start`, its first
/// bytes may be the end of a value the cut split, and they go too.
pub fn mask_tail(text: &str, values: &[String], cut_start: bool) -> String {
    let Some(m) = Matcher::new(values) else { return text.to_string() };
    let masked = m.mask_all(text.as_bytes());
    let from = if cut_start { m.partial_start(&masked) } else { 0 };
    String::from_utf8_lossy(&masked[from..]).into_owned()
}

/// Masked output, cut at the cap: what a log keeps of the raw stream it's given.
struct Shaper {
    masker: Masker,
    cap: u64,
    /// Masked bytes given out.
    out: u64,
    /// The cap was reached.
    cut: bool,
    marked: bool,
}

impl Shaper {
    /// The next masked bytes to keep; `last` with `truncated` when the raw stream was cut before
    /// its end (the held-back bytes may begin a value and go unseen).
    fn take(&mut self, raw: &[u8], last: bool, truncated: bool) -> Vec<u8> {
        let mut data = if self.cut { Vec::new() } else { self.masker.push(raw) };
        if last && !self.cut {
            if truncated {
                self.masker.discard();
            } else {
                data.extend(self.masker.finish());
            }
        }
        let room = self.cap.saturating_sub(self.out) as usize;
        if data.len() > room {
            data.truncate(room);
            self.cut = true;
        }
        self.out += data.len() as u64;
        if last && (self.cut || truncated) && !self.marked {
            self.marked = true;
            self.cut = true;
            data.extend_from_slice(cut_marker(self.cap).as_bytes());
        }
        data
    }
}

/// How far a log is: bytes in object storage, whether it ended, whether it was cut, whether its
/// end couldn't be written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogProgress {
    pub bytes: u64,
    pub done: bool,
    pub cut: bool,
    pub incomplete: bool,
    /// What its run waits for before it starts, when that's worth saying.
    pub waits: Option<&'static str>,
}

/// A run's log while it's written. Cheap to clone; the runner writes to it from anywhere
/// ([`RunLog::write`] only appends), a task of its own masks it and puts it in object storage.
#[derive(Clone)]
pub struct RunLog(Arc<Inner>);

struct Inner {
    code: Weak<Code>,
    repo: String,
    number: i64,
    cap: u64,
    pending: Mutex<Pending>,
    /// Nothing is taken, written or served until the check's values are given ([`RunLog::mask`]).
    arm: Mutex<Arm>,
    /// What the run's size costs and when its job started preparing: a run stopped part-way is
    /// charged for the time it had.
    meter: Mutex<Option<(crate::Billing, Instant)>>,
    flush: tokio::sync::Mutex<Flush>,
    progress: watch::Sender<LogProgress>,
    /// Why the log stops short of the job's output, when it does (the first reason given).
    short: Mutex<Option<String>>,
    /// A person stopped the run: a runner that watches this stops its job and keeps what it
    /// printed up to then ([`RunLog::stopping`]).
    stop: watch::Sender<bool>,
    wake: tokio::sync::Notify,
    closed: AtomicBool,
}

/// Whether a log has its values.
enum Arm {
    /// Not yet: output written now has no masker, so none is taken.
    Unarmed,
    Armed(Option<Arc<Matcher>>),
    /// Output came before the values, or the values came twice: nothing more is taken, and the
    /// log is incomplete. What was taken while armed is kept (masked).
    Refused(Option<Arc<Matcher>>),
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    /// Raw bytes taken.
    accepted: u64,
    /// No more taken: past the cap and what masking it needs.
    full: bool,
}

struct Flush {
    shaper: Shaper,
    /// The last chunk's bytes so far.
    chunk: Vec<u8>,
    index: u64,
    /// Masked bytes in object storage.
    out: u64,
    /// The last chunk changed since it was last put.
    dirty: bool,
    /// The masker took its values.
    armed: bool,
    /// The line saying why the log stops short was added (the last flush can be tried again).
    short_said: bool,
}

impl RunLog {
    fn make(code: Weak<Code>, repo: &str, number: i64, cap: u64, closed: bool) -> RunLog {
        let (progress, _) = watch::channel(LogProgress::default());
        let shaper = Shaper { masker: Masker::default(), cap, out: 0, cut: false, marked: false };
        RunLog(Arc::new(Inner {
            code,
            repo: repo.to_string(),
            number,
            cap,
            pending: Mutex::new(Pending::default()),
            arm: Mutex::new(Arm::Unarmed),
            meter: Mutex::new(None),
            flush: tokio::sync::Mutex::new(Flush { shaper, chunk: Vec::new(), index: 0, out: 0, dirty: false, armed: false, short_said: false }),
            progress,
            short: Mutex::new(None),
            stop: watch::channel(false).0,
            wake: Default::default(),
            closed: AtomicBool::new(closed),
        }))
    }

    /// A log kept in `code`'s object store; its writer runs until [`RunLog::finish`] (or until
    /// every handle is gone).
    pub(crate) fn start(code: &Arc<Code>, repo: &str, number: i64) -> RunLog {
        let log = RunLog::make(Arc::downgrade(code), repo, number, code.config.ci_runs.log_cap, false);
        let weak = Arc::downgrade(&log.0);
        tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else { return };
                if inner.closed.load(Ordering::Acquire) {
                    return;
                }
                let wake = inner.wake.notified();
                RunLog(inner.clone()).flush(false).await;
                tokio::select! {
                    _ = tokio::time::sleep(FLUSH_EVERY) => {}
                    _ = wake => {}
                }
            }
        });
        log
    }

    /// A log that keeps nothing: for runs with no record (a runner called outside roll CI).
    pub fn discard() -> RunLog {
        RunLog::make(Weak::new(), "", 0, 0, true)
    }

    pub fn number(&self) -> i64 {
        self.0.number
    }

    /// The check's secret values (`&[]` for none): called exactly once, before the job can print
    /// anything. Until then nothing is taken; a second call refuses the rest of the log.
    pub fn mask(&self, values: &[String]) {
        let mut arm = self.0.arm.lock();
        *arm = match std::mem::replace(&mut *arm, Arm::Unarmed) {
            Arm::Unarmed => Arm::Armed(Matcher::new(values)),
            // Refused for output that came first: nothing more is taken, but the values are kept,
            // so an error masked later (`mask_text`) still masks them.
            Arm::Refused(None) => Arm::Refused(Matcher::new(values)),
            Arm::Armed(m) | Arm::Refused(m) => {
                tracing::error!(repo = %self.0.repo, run = self.0.number, "a run's secret values were given twice: the rest of its log is refused");
                self.short("roll's runner gave the check's secret values twice, so nothing after that is kept");
                Arm::Refused(m)
            }
        };
    }

    /// `text` masked with the check's values (an error that may quote them). Before they're
    /// given there's nothing to mask: they weren't read.
    pub fn mask_text(&self, text: &str) -> String {
        let m = match &*self.0.arm.lock() {
            Arm::Armed(m) | Arm::Refused(m) => m.clone(),
            Arm::Unarmed => None,
        };
        match m {
            Some(m) => String::from_utf8_lossy(&m.mask_all(text.as_bytes())).into_owned(),
            None => text.to_string(),
        }
    }

    /// What the run waits for before its job starts; `None`: nothing any more.
    pub fn waits(&self, why: Option<&'static str>) {
        self.0.progress.send_if_modified(|p| std::mem::replace(&mut p.waits, why) != why);
    }

    /// The job starts preparing now, and an hour of its size costs `billing`: what a run stopped
    /// before it ended is charged for.
    pub fn meter(&self, billing: crate::Billing) {
        *self.0.meter.lock() = Some((billing, Instant::now()));
    }

    /// The meter, and the time since it started.
    pub fn metered(&self) -> Option<(crate::Billing, Duration)> {
        self.0.meter.lock().map(|(b, at)| (b, at.elapsed()))
    }

    /// Output as the job wrote it, taken as it is (masking happens on the writer's task, never
    /// under this lock). Past the cap and what masking it needs, nothing more is taken.
    pub fn write(&self, data: &[u8]) {
        if data.is_empty() || self.0.code.strong_count() == 0 || self.0.closed.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut arm = self.0.arm.lock();
            match &*arm {
                Arm::Armed(_) => {}
                Arm::Refused(_) => return,
                // Output before the values: it can't be masked, so it's dropped, and so is the
                // rest (the job is already printing).
                Arm::Unarmed => {
                    tracing::error!(repo = %self.0.repo, run = self.0.number, "a run printed before its secret values were given: its log is refused");
                    *arm = Arm::Refused(None);
                    self.short("the job printed before roll's runner gave it its secret values to mask, so none of its output is kept");
                    return;
                }
            }
        }
        let ready = {
            let mut p = self.0.pending.lock();
            if p.full {
                return;
            }
            let room = (self.0.cap + PAST_CAP).saturating_sub(p.accepted) as usize;
            let take = data.len().min(room);
            p.bytes.extend_from_slice(&data[..take]);
            p.accepted += take as u64;
            p.full = take < data.len();
            p.bytes.len() as u64 >= CHUNK
        };
        if ready {
            self.0.wake.notify_one();
        }
    }

    pub fn progress(&self) -> LogProgress {
        *self.0.progress.borrow()
    }

    /// The log stops short of the job's output, for this reason (the runner couldn't read all of
    /// it, or the log refused it): `log.incomplete` says so, and the log ends with a line saying
    /// why. The first reason given stands.
    pub fn short(&self, why: &str) {
        {
            let mut s = self.0.short.lock();
            if s.is_none() {
                *s = Some(why.to_string());
            }
        }
        self.0.progress.send_modify(|p| p.incomplete = true);
    }

    /// Why the log stops short, when it does.
    pub fn short_why(&self) -> Option<String> {
        self.0.short.lock().clone()
    }

    /// Whether the log takes nothing more: it reached its cap (and what masking it needs). A
    /// runner can stop reading the job's output then; only its end still matters (the summary).
    pub fn full(&self) -> bool {
        self.0.pending.lock().full
    }

    /// Ask the runner to stop the job: whether a runner is watching ([`RunLog::stopping`]) and
    /// will end once it has.
    pub fn stop(&self) -> bool {
        self.0.stop.send_replace(true);
        self.0.stop.receiver_count() > 0
    }

    /// True once a person stopped the run: a runner that holds this stops its job, keeps what it
    /// printed up to then, and returns.
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.0.stop.subscribe()
    }

    pub fn subscribe(&self) -> watch::Receiver<LogProgress> {
        self.0.progress.subscribe()
    }

    /// Mask and write out what's waiting; with `last`, the end of the stream too. Whether
    /// everything reached object storage.
    async fn flush(&self, last: bool) -> bool {
        let inner = &self.0;
        let Some(code) = inner.code.upgrade() else { return true };
        let mut f = inner.flush.lock().await;
        if !f.armed {
            let m = match &*inner.arm.lock() {
                // Nothing can be waiting: nothing is taken before the values.
                Arm::Unarmed => return true,
                Arm::Armed(m) | Arm::Refused(m) => m.clone(),
            };
            f.armed = true;
            f.shaper.masker = Masker::of(m);
        }
        let (raw, full) = {
            let mut p = inner.pending.lock();
            (std::mem::take(&mut p.bytes), p.full)
        };
        let mut data = f.shaper.take(&raw, last, full);
        if last && !f.short_said && let Some(why) = inner.short.lock().clone() {
            f.short_said = true;
            data.extend_from_slice(short_marker(&why).as_bytes());
        }
        if !data.is_empty() {
            f.chunk.extend_from_slice(&data);
            f.dirty = true;
        }
        let mut ok = true;
        // Full chunks first, each once; then the last one as it is so far.
        while f.chunk.len() as u64 >= CHUNK {
            let rest = f.chunk.split_off(CHUNK as usize);
            let full_chunk = std::mem::replace(&mut f.chunk, rest);
            if let Err(e) = code.objects.put(&chunk_key(&inner.repo, inner.number, f.index), Bytes::from(full_chunk.clone())).await {
                // Kept in memory and tried again at the next flush.
                warn!(repo = %inner.repo, run = inner.number, error = %format!("{e:#}"), "writing a CI log chunk");
                let mut back = full_chunk;
                back.extend_from_slice(&f.chunk);
                f.chunk = back;
                ok = false;
                break;
            }
            f.index += 1;
            f.out += CHUNK;
            f.dirty = !f.chunk.is_empty();
        }
        if ok && f.dirty {
            match code.objects.put(&chunk_key(&inner.repo, inner.number, f.index), Bytes::from(f.chunk.clone())).await {
                Ok(()) => f.dirty = false,
                Err(e) => {
                    warn!(repo = %inner.repo, run = inner.number, error = %format!("{e:#}"), "writing a CI log chunk");
                    ok = false;
                }
            }
        }
        let bytes = if f.dirty { f.out } else { f.out + f.chunk.len() as u64 };
        let cut = f.shaper.cut || full;
        inner.progress.send_modify(|p| {
            p.bytes = bytes;
            p.cut = cut;
        });
        ok
    }

    /// The run ended: write out the rest (tried again a few times) and stop the writer. Returns
    /// where the log ended; followers hear it ended from [`RunLog::ended`], once the run's record
    /// says how.
    pub async fn finish(&self) -> LogProgress {
        // A run that ended before its values were read (refused for its size, cancelled while it
        // waited, the runner's error) printed nothing: no values are needed for no output.
        {
            let mut arm = self.0.arm.lock();
            if matches!(*arm, Arm::Unarmed) {
                *arm = Arm::Armed(None);
            }
        }
        if !self.0.closed.swap(true, Ordering::AcqRel) {
            let mut wait = Duration::from_millis(200);
            let mut tries = 0;
            while !self.flush(true).await {
                tries += 1;
                if tries >= LAST_TRIES {
                    self.short("object storage refused the end of the log");
                    break;
                }
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
        }
        self.progress()
    }

    /// The run's record is written: followers read the rest and stop.
    pub fn ended(&self) {
        self.0.progress.send_modify(|p| p.done = true);
    }
}

/// A piece of a log, as the API gives it: `[offset, next)` of `size` bytes so far, as text.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub offset: u64,
    pub next: u64,
    pub text: String,
}

/// `[from, to)` moved to UTF-8 character boundaries of `data` (which starts at byte `start` of the
/// log): a piece never splits a character, so a reader joining pieces gets the text whole.
fn on_chars(data: &[u8], at_end: bool) -> (usize, usize) {
    let mut a = 0;
    while a < data.len() && a < 3 && (data[a] & 0xC0) == 0x80 {
        a += 1;
    }
    let mut b = data.len();
    if !at_end {
        // Back off an incomplete sequence at the end.
        let mut i = b;
        while i > a && b - i < 4 {
            i -= 1;
            let c = data[i];
            if c & 0xC0 != 0x80 {
                let need = if c >= 0xF0 { 4 } else if c >= 0xE0 { 3 } else if c >= 0xC0 { 2 } else { 1 };
                if b - i < need {
                    b = i;
                }
                break;
            }
        }
    }
    (a, b)
}

impl Code {
    /// Bytes `[offset, offset + limit)` of run `number`'s log, of the `size` in object storage.
    /// `size` is the end of the log when it's done: the end of a piece is moved back off a split
    /// character only before it.
    pub(crate) async fn read_log(&self, repo_id: &str, number: i64, offset: u64, limit: u64, size: u64, done: bool) -> anyhow::Result<Slice> {
        let start = offset.min(size);
        let end = start.saturating_add(limit).min(size);
        let mut data = Vec::with_capacity((end - start) as usize);
        let mut at = start;
        while at < end {
            let i = at / CHUNK;
            let within = at % CHUNK;
            let upto = ((i + 1) * CHUNK).min(end);
            let got = self.objects.get_range(&chunk_key(repo_id, number, i), within..within + (upto - at)).await?.unwrap_or_default();
            if got.is_empty() {
                break;
            }
            at += got.len() as u64;
            data.extend_from_slice(&got);
        }
        let at_end = done && start + data.len() as u64 >= size;
        let (a, b) = on_chars(&data, at_end);
        Ok(Slice { offset: start + a as u64, next: start + b as u64, text: String::from_utf8_lossy(&data[a..b]).into_owned() })
    }

    /// How many bytes of a log are in object storage, from the objects themselves: for a run whose
    /// process went away before it ended.
    pub async fn stored_log_bytes(&self, repo_id: &str, number: i64) -> u64 {
        match self.objects.list(&log_prefix(repo_id, number)).await {
            Ok(objects) => objects.iter().map(|(_, n)| *n).sum(),
            Err(_) => 0,
        }
    }

    /// Remove these runs' logs: the runs whose logs are gone.
    pub(crate) async fn delete_logs(&self, repo_id: &str, numbers: &[i64]) -> Vec<i64> {
        let mut gone = Vec::with_capacity(numbers.len());
        for n in numbers {
            match self.objects.delete_prefix(&log_prefix(repo_id, *n)).await {
                Ok(_) => gone.push(*n),
                Err(e) => warn!(repo = %repo_id, run = n, error = %format!("{e:#}"), "removing a pruned run's log (its record stays, tried again later)"),
            }
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_values_are_masked_in_a_checks_summary() {
        let secrets = ["sk_live_abcdef".to_string(), "-----BEGIN KEY-----\nMIIBOgIBAAJBAKj34GkxFhD9\n-----END KEY-----".to_string(), "abc".to_string()];
        let log = "key sk_live_abcdef\nMIIBOgIBAAJBAKj34GkxFhD9\nabc is fine";
        assert_eq!(mask(log, &secrets), "key ***\n***\nabc is fine");
        // A stored line with trailing whitespace, printed trimmed.
        assert_eq!(mask("token: hunter22-x", &["hunter22-x  \r\n".to_string()]), "token: ***");
        // Two values overlapping in the text leave nothing of either.
        let pair = ["abcdefgh".to_string(), "efghijklmn".to_string()];
        assert_eq!(mask("x abcdefghijklmn y abcdefgh efghijklmn", &pair), "x *** y *** ***");
    }

    /// For values that are prefixes of, contained in and overlapping each other, any split of a
    /// text into pieces masks exactly as masking the whole text does.
    #[test]
    fn a_stream_masks_exactly_as_the_whole_text() {
        use base64::Engine;
        // Prefixes (password-123 of password-123-and-more), containment (the URL holds it),
        // overlaps (abcdefgh, cdefghij, efghijklmn chain), and an encoded form.
        let values: Vec<String> = ["password-123", "password-123-and-more", "postgres://app:password-123@db/x", "abcdefgh", "cdefghij", "efghijklmn", "user:tok-42-xyz"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode("user:tok-42-xyz");
        let texts = [
            format!("url postgres://app:password-123@db/x and password-123-and-more then password-123. {b64} abcdefghij cdefghijk password-123"),
            "abcdefghij abcdefgh cdefghij abcdefghcdefghij abcdefghijklmn x efghijklmnabcdefgh".to_string(),
            "plain text with no values in it at all".to_string(),
        ];
        // One matcher for every stream, and each text's whole-text result once: building an
        // automaton per split is what would make this slow, not the splits.
        let matcher = Matcher::new(&values).expect("values long enough to mask");
        let streamed = |t: &[u8], cuts: &[usize]| {
            let mut m = Masker::of(Some(matcher.clone()));
            let (mut out, mut at) = (Vec::new(), 0);
            for &c in cuts {
                out.extend(m.push(&t[at..c]));
                at = c;
            }
            out.extend(m.push(&t[at..]));
            out.extend(m.finish());
            out
        };
        for t in &texts {
            let b = t.as_bytes();
            let want = matcher.mask_all(b);
            assert_eq!(want, mask(t, &values).into_bytes(), "the one masker, whole");
            // Every one and two split points.
            for i in 0..=b.len() {
                assert_eq!(streamed(b, &[i]), want, "split at {i} of {t}");
                for j in i..=b.len() {
                    assert_eq!(streamed(b, &[i, j]), want, "splits {i}, {j} of {t}");
                }
            }
            // Byte by byte.
            let all: Vec<usize> = (1..b.len()).collect();
            assert_eq!(streamed(b, &all), want);
        }
        // A long text, a seeded sample of splits.
        let long: String = (0..2000).map(|i| match i % 7 { 0 => "password-123-and-more ", 3 => "abcdefghij ", 5 => b64.as_str(), _ => "filler " }).collect();
        let want = matcher.mask_all(long.as_bytes());
        let mut seed: u64 = 42;
        for _ in 0..200 {
            let mut cuts = Vec::new();
            let mut at = 0;
            while at < long.len() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                at += 1 + (seed >> 33) as usize % 97;
                if at < long.len() {
                    cuts.push(at);
                }
            }
            assert!(streamed(long.as_bytes(), &cuts) == want);
        }
    }

    /// Values that chain without end (`a`×6 to `a`×55) over output of nothing but `a`, in small
    /// pieces: each byte is scanned a bounded number of times, the open spans stay few, and
    /// nothing is given out until the chain ends.
    #[test]
    fn chained_overlaps_cost_work_linear_in_the_output() {
        let values: Vec<String> = (6..=55).map(|n| "a".repeat(n)).collect();
        let m = Matcher::new(&values).unwrap();
        let mut s = Masker::of(Some(m.clone()));
        let (piece, pieces) = (64usize, 4096usize);
        let mut out = Vec::new();
        for _ in 0..pieces {
            out.extend(s.push(&[b'a'; 64]));
        }
        out.extend(s.finish());
        let n = (piece * pieces) as u64;
        // Each piece scans itself and the look-back before it (the longest pattern but one).
        assert!(s.scan.scanned <= n + pieces as u64 * (m.max as u64 - 1), "scanned {} for {n}", s.scan.scanned);
        assert!(s.scan.peak <= m.max + 1, "{} spans open at once", s.scan.peak);
        assert!(s.scan.window.is_empty() && s.scan.open.is_empty());
        assert_eq!(out, b"***", "one span, given out at the end");
        assert!(s.push(b"").is_empty(), "a piece with nothing in it does nothing");
    }

    /// Values past what roll masks: the runner refuses the run; anything masked with them is
    /// withheld whole, never shown.
    #[test]
    fn values_past_the_limits_withhold_everything() {
        let many: Vec<String> = (0..=MAX_VALUES).map(|i| format!("value-{i:06}")).collect();
        let long = vec!["x".repeat(MAX_VALUE_BYTES + 1)];
        let big: Vec<String> = (0..5).map(|i| format!("{i}{}", "y".repeat(MAX_VALUE_BYTES - 10))).collect();
        for values in [&many, &long, &big] {
            assert!(too_many_to_mask(values).is_some());
            let text = format!("printed {}", values[0]);
            assert_eq!(mask(&text, values).as_bytes(), WITHHELD);
            let mut s = Masker::new(values);
            let mut out = s.push(text.as_bytes());
            out.extend(s.finish());
            assert_eq!(out, WITHHELD);
        }
        assert!(too_many_to_mask(&["ok-value-1".to_string()]).is_none());
    }

    #[test]
    fn a_value_split_across_pieces_and_its_encodings_are_masked() {
        use base64::Engine;
        let secret = "hunter2/very-secret".to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}"));
        let text = format!("one {secret} two {} three {b64} four", secret.replace('/', "%2F"));
        let mut m = Masker::new(std::slice::from_ref(&secret));
        let mut out = Vec::new();
        for b in text.as_bytes().chunks(1) {
            out.extend(m.push(b));
        }
        out.extend(m.finish());
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains("hunter2"), "{out}");
        assert!(!out.contains(&b64[8..]), "base64 inside a longer text: {out}");
        assert!(out.starts_with("one *** two *** three ") && out.ends_with(" four"), "{out}");
        assert_eq!(mask(&text, &[]), text);
    }

    /// A value straddling the cap, in masked output and in the raw stream's own limit, keeps no
    /// part of itself.
    #[test]
    fn a_value_straddling_the_cap_keeps_no_part_of_it() {
        const V: &str = "sk_live_0123456789abcdef";
        let values = [V.to_string()];
        for cap in 90..130u64 {
            let mut s = Shaper { masker: Masker::new(&values), cap, out: 0, cut: false, marked: false };
            let text = format!("{}{V} and more after it", "x".repeat(100));
            let mut kept = s.take(&text.as_bytes()[..110], false, false);
            kept.extend(s.take(&text.as_bytes()[110..], true, false));
            let kept = String::from_utf8_lossy(&kept).into_owned();
            for n in 3..V.len() {
                assert!(!kept.contains(&V[..n]), "cap {cap}: kept {kept:?}");
            }
            // 100 x, the mask, 18 more.
            assert_eq!(s.cut, cap < 121, "cap {cap}");
        }
        // The raw stream cut (nothing more taken) inside a value: what was held back goes.
        let mut s = Shaper { masker: Masker::new(&values), cap: 1 << 20, out: 0, cut: false, marked: false };
        let text = format!("{}{}", "y".repeat(50), &V[..12]);
        let mut kept = s.take(text.as_bytes(), false, false);
        kept.extend(s.take(b"", true, true));
        let kept = String::from_utf8_lossy(&kept).into_owned();
        assert!(!kept.contains("sk_live") && kept.contains("[roll: the log was cut here"), "{kept}");
    }

    /// A summary's tail that starts inside a value keeps none of it.
    #[test]
    fn a_tail_starting_inside_a_value_keeps_none_of_it() {
        let values = ["sk_live_0123456789abcdef".to_string()];
        assert_eq!(mask_tail("456789abcdef then the end", &values, true), " then the end");
        assert_eq!(mask_tail("456789abcdef then the end", &values, false), "456789abcdef then the end", "not a cut: not a value's end");
        assert_eq!(mask_tail("; sk_live_0123456789abcdef y", &values, true), "; *** y");
    }

    #[test]
    fn pieces_keep_characters_whole() {
        let s = "aé€😀".as_bytes();
        assert_eq!(on_chars(&s[..2], false), (0, 1), "é cut in half waits");
        assert_eq!(on_chars(&s[..3], false), (0, 3));
        assert_eq!(on_chars(&s[2..], false), (1, 8), "a continuation byte at the start is skipped");
        assert_eq!(on_chars(s, true), (0, s.len()));
    }
}
