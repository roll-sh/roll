//! A run's whole output (docs/code/ci-runs.md, "Logs"): masked as it comes, written to object
//! storage in chunks while the run goes so a reader can follow it, and cut at a hard cap, said
//! where it's cut.
//!
//! - **Keys.** `code/<repo id>/ci/runs/<number>/<chunk>`: chunk `i` holds bytes
//!   `[i × CHUNK, (i + 1) × CHUNK)` of the masked log. The last chunk is written again as it grows,
//!   so a byte offset names its chunk without an index. They sit under the repo's prefix, which
//!   code-store removes with the repo.
//! - **Masking.** Every byte goes through one [`Masker`] before it's kept, shown or sent: the
//!   check's secret values, line by line as a summary always was, and their base64 and
//!   percent-encoded forms. The masker holds back the last few bytes until more output (or the
//!   end) says they aren't the start of a value, so a value split across two writes or two chunks
//!   is still masked whole.
//! - **Durable bytes.** A reader is given only bytes already in object storage
//!   ([`LogProgress::bytes`]); the owner node's live registry says how many while the run goes,
//!   the run's record once it ended.

use crate::Code;
use bytes::Bytes;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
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

/// Replaces secret values in output. Built once per run from the check's values; `push` masks a
/// stream piece by piece, [`mask`] a whole text.
#[derive(Clone, Default)]
pub struct Masker {
    /// Longest first, so a value inside another is masked whole.
    patterns: Vec<Vec<u8>>,
    /// Masked output not yet given out: it may be the start of a value.
    carry: Vec<u8>,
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

impl Masker {
    pub fn new(values: &[String]) -> Masker {
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        for v in values {
            for line in v.lines().filter(|l| l.trim().len() >= MIN_SECRET) {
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
        patterns.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        patterns.dedup();
        Masker { patterns, carry: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    fn replace(&self, mut buf: Vec<u8>) -> Vec<u8> {
        for p in &self.patterns {
            if buf.len() < p.len() {
                continue;
            }
            let mut out = Vec::with_capacity(buf.len());
            let mut i = 0;
            while i < buf.len() {
                if buf[i..].starts_with(p) {
                    out.extend_from_slice(MASK);
                    i += p.len();
                } else {
                    out.push(buf[i]);
                    i += 1;
                }
            }
            buf = out;
        }
        buf
    }

    /// The next piece of a stream: what can be given out masked now. The last (longest value −
    /// 1) bytes wait for the next piece, as they may begin a value it ends.
    pub fn push(&mut self, data: &[u8]) -> Vec<u8> {
        let hold = self.patterns.first().map_or(0, |p| p.len() - 1);
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        let mut masked = self.replace(buf);
        let keep = masked.len().min(hold);
        self.carry = masked.split_off(masked.len() - keep);
        masked
    }

    /// The end of the stream: whatever was held back, masked.
    pub fn finish(&mut self) -> Vec<u8> {
        let rest = std::mem::take(&mut self.carry);
        self.replace(rest)
    }
}

/// `text` with every secret value in `values` (and its encoded forms) replaced by `***`: the one
/// masker for a check's summary and its log.
pub fn mask(text: &str, values: &[String]) -> String {
    let m = Masker::new(values);
    if m.is_empty() {
        return text.to_string();
    }
    String::from_utf8_lossy(&m.replace(text.as_bytes().to_vec())).into_owned()
}

/// How far a log is: bytes in object storage, whether it ended, whether it was cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogProgress {
    pub bytes: u64,
    pub done: bool,
    pub cut: bool,
}

/// A run's log while it's written. Cheap to clone; the runner writes to it from anywhere
/// ([`RunLog::write`] doesn't wait), a task of its own puts it in object storage.
#[derive(Clone)]
pub struct RunLog(Arc<Inner>);

struct Inner {
    code: Weak<Code>,
    repo: String,
    number: i64,
    cap: u64,
    state: Mutex<State>,
    flush: tokio::sync::Mutex<Flush>,
    progress: watch::Sender<LogProgress>,
    wake: tokio::sync::Notify,
    closed: AtomicBool,
}

#[derive(Default)]
struct State {
    pending: Vec<u8>,
    /// Raw bytes taken (up to the cap).
    accepted: u64,
    cut: bool,
    masker: Masker,
}

#[derive(Default)]
struct Flush {
    /// The last chunk's bytes so far.
    chunk: Vec<u8>,
    index: u64,
    /// Masked bytes in object storage.
    out: u64,
    /// The last chunk changed since it was last put.
    dirty: bool,
}

impl RunLog {
    /// A log kept in `code`'s object store; its writer runs until [`RunLog::finish`] (or until
    /// every handle is gone).
    pub(crate) fn start(code: &Arc<Code>, repo: &str, number: i64) -> RunLog {
        let (progress, _) = watch::channel(LogProgress::default());
        let log = RunLog(Arc::new(Inner {
            code: Arc::downgrade(code),
            repo: repo.to_string(),
            number,
            cap: code.config.ci_runs.log_cap,
            state: Mutex::new(State::default()),
            flush: Default::default(),
            progress,
            wake: Default::default(),
            closed: AtomicBool::new(false),
        }));
        let weak = Arc::downgrade(&log.0);
        tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else { return };
                if inner.closed.load(Ordering::Acquire) {
                    return;
                }
                let wake = inner.wake.notified();
                RunLog(inner.clone()).flush(false).await;
                drop(inner);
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
        let (progress, _) = watch::channel(LogProgress::default());
        RunLog(Arc::new(Inner {
            code: Weak::new(),
            repo: String::new(),
            number: 0,
            cap: 0,
            state: Mutex::new(State::default()),
            flush: Default::default(),
            progress,
            wake: Default::default(),
            closed: AtomicBool::new(true),
        }))
    }

    pub fn number(&self) -> i64 {
        self.0.number
    }

    /// The check's secret values: masked in everything written from now on. Called once, before
    /// the job starts.
    pub fn mask(&self, values: &[String]) {
        self.0.state.lock().masker = Masker::new(values);
    }

    /// Output as the job wrote it. Past the cap, the log says where it was cut and takes no more.
    pub fn write(&self, data: &[u8]) {
        if data.is_empty() || self.0.code.strong_count() == 0 || self.0.closed.load(Ordering::Relaxed) {
            return;
        }
        let ready = {
            let mut st = self.0.state.lock();
            if st.cut {
                return;
            }
            let room = self.0.cap.saturating_sub(st.accepted) as usize;
            let take = data.len().min(room);
            st.pending.extend_from_slice(&data[..take]);
            st.accepted += take as u64;
            if take < data.len() {
                st.cut = true;
                st.pending.extend_from_slice(cut_marker(self.0.cap).as_bytes());
            }
            st.pending.len() as u64 >= CHUNK
        };
        if ready {
            self.0.wake.notify_one();
        }
    }

    pub fn progress(&self) -> LogProgress {
        *self.0.progress.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<LogProgress> {
        self.0.progress.subscribe()
    }

    /// Write out what's waiting; with `last`, what the masker held back too, and the log is done.
    async fn flush(&self, last: bool) {
        let inner = &self.0;
        let Some(code) = inner.code.upgrade() else { return };
        let mut f = inner.flush.lock().await;
        let (data, cut) = {
            let mut st = inner.state.lock();
            let pending = std::mem::take(&mut st.pending);
            let mut data = st.masker.push(&pending);
            if last {
                data.extend(st.masker.finish());
            }
            (data, st.cut)
        };
        if !data.is_empty() {
            f.chunk.extend_from_slice(&data);
            f.dirty = true;
        }
        // Full chunks first, each once; then the last one as it is so far.
        while f.chunk.len() as u64 >= CHUNK {
            let rest = f.chunk.split_off(CHUNK as usize);
            let full = std::mem::replace(&mut f.chunk, rest);
            if let Err(e) = code.objects.put(&chunk_key(&inner.repo, inner.number, f.index), Bytes::from(full.clone())).await {
                // Kept in memory and tried again at the next flush.
                warn!(repo = %inner.repo, run = inner.number, error = %format!("{e:#}"), "writing a CI log chunk");
                let mut back = full;
                back.extend_from_slice(&f.chunk);
                f.chunk = back;
                return;
            }
            f.index += 1;
            f.out += CHUNK;
            f.dirty = !f.chunk.is_empty();
        }
        if f.dirty {
            match code.objects.put(&chunk_key(&inner.repo, inner.number, f.index), Bytes::from(f.chunk.clone())).await {
                Ok(()) => f.dirty = false,
                Err(e) => warn!(repo = %inner.repo, run = inner.number, error = %format!("{e:#}"), "writing a CI log chunk"),
            }
        }
        let bytes = if f.dirty { f.out } else { f.out + f.chunk.len() as u64 };
        inner.progress.send_replace(LogProgress { bytes, done: false, cut });
    }

    /// The run ended: write out the rest and stop the writer. Returns where the log ended;
    /// followers hear it ended from [`RunLog::ended`], once the run's record says how.
    pub async fn finish(&self) -> LogProgress {
        if !self.0.closed.swap(true, Ordering::AcqRel) {
            self.flush(true).await;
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
    pub(crate) async fn stored_log_bytes(&self, repo_id: &str, number: i64) -> u64 {
        match self.objects.list(&log_prefix(repo_id, number)).await {
            Ok(objects) => objects.iter().map(|(_, n)| *n).sum(),
            Err(_) => 0,
        }
    }

    pub(crate) async fn delete_logs(&self, repo_id: &str, numbers: &[i64]) {
        for n in numbers {
            if let Err(e) = self.objects.delete_prefix(&log_prefix(repo_id, *n)).await {
                warn!(repo = %repo_id, run = n, error = %format!("{e:#}"), "removing a pruned run's log");
            }
        }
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
    }

    #[test]
    fn a_value_split_across_pieces_and_its_encodings_are_masked() {
        use base64::Engine;
        let secret = "hunter2/very-secret".to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}"));
        let text = format!("one {secret} two {} three {b64} four", secret.replace('/', "%2F"));
        let mut m = Masker::new(std::slice::from_ref(&secret));
        let mut out = Vec::new();
        // Every split point, byte by byte.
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

    #[test]
    fn pieces_keep_characters_whole() {
        let s = "aé€😀".as_bytes();
        assert_eq!(on_chars(&s[..2], false), (0, 1), "é cut in half waits");
        assert_eq!(on_chars(&s[..3], false), (0, 3));
        assert_eq!(on_chars(&s[2..], false), (1, 8), "a continuation byte at the start is skipped");
        assert_eq!(on_chars(s, true), (0, s.len()));
    }
}
