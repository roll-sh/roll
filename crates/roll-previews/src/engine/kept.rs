//! A preview's starts' and jobs' output kept past their containers (docs/previews.md, "Kept
//! output"), and its jobs' output followed while they run (`…/logs?job=…&follow=1`). Both are
//! masked as its logs are, here in the engine, with the same masks (`masks.rs`).

use super::*;
use crate::store::KEPT_OUTPUT_BYTES;
use std::collections::VecDeque;

/// How far a follower may fall behind a running job, in lines, before it's told some were
/// skipped.
const LIVE_LAG: usize = 1024;

/// A job running on this node: its output so far (its end, [`KEPT_OUTPUT_BYTES`] at most) and
/// its lines to whoever follows it.
pub struct LiveJob {
    out: Mutex<Output>,
}

#[derive(Default)]
struct Output {
    lines: VecDeque<String>,
    bytes: usize,
    cut: bool,
    /// What came after the last newline.
    partial: Vec<u8>,
    /// Anything came through the watch at all (a backend that doesn't stream answers only with
    /// its output's tail).
    any: bool,
    /// Taken when the job ends, which ends its followers.
    tx: Option<tokio::sync::broadcast::Sender<String>>,
}

impl Output {
    fn line(&mut self, raw: &[u8]) {
        let line = String::from_utf8_lossy(raw).trim_end_matches('\r').to_string();
        if let Some(tx) = &self.tx {
            let _ = tx.send(line.clone());
        }
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.bytes > KEPT_OUTPUT_BYTES {
            let Some(old) = self.lines.pop_front() else { break };
            self.bytes -= old.len() + 1;
            self.cut = true;
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.any |= !data.is_empty();
        self.partial.extend_from_slice(data);
        while let Some(i) = self.partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=i).collect();
            self.line(&line[..i]);
        }
        // A line longer than everything kept: what came of it so far, as a line of its own.
        if self.partial.len() > KEPT_OUTPUT_BYTES {
            let line = std::mem::take(&mut self.partial);
            self.line(&line);
        }
    }

    /// The job ended: the rest of its last line, and its followers let go.
    fn end(&mut self) -> String {
        if !self.partial.is_empty() {
            let line = std::mem::take(&mut self.partial);
            self.line(&line);
        }
        self.tx.take();
        self.lines.iter().map(String::as_str).collect::<Vec<_>>().join("\n")
    }
}

impl Engine {
    /// Job `what` starts on preview `id`: followed from now on (`…/logs?job=`), its output given
    /// to the watch, then to [`Engine::job_ended`] when it ends.
    pub(super) fn job_started(&self, id: &str, what: &str) -> (Arc<LiveJob>, code_preview::docker::Watch) {
        let (tx, _) = tokio::sync::broadcast::channel(LIVE_LAG);
        let live = Arc::new(LiveJob { out: Mutex::new(Output { tx: Some(tx), ..Output::default() }) });
        self.jobs_live.lock().insert((id.to_string(), what.to_string()), live.clone());
        let to = live.clone();
        (live, Arc::new(move |data: &[u8]| to.out.lock().push(data)))
    }

    /// Job `what` ended (`ok`: it exited 0): no longer followed, and its output kept for the
    /// preview's head and attempt; `tail`, the backend's answer, where nothing came through the
    /// watch.
    pub(super) async fn job_ended(&self, r: &Row, what: &str, live: &Arc<LiveJob>, ok: bool, tail: &str) {
        self.job_ended_at(&r.id, r.build(), what, live, ok, tail).await;
    }

    /// [`Engine::job_ended`] for `head`: the output it kept (before masking).
    async fn job_ended_at(&self, id: &str, head: &str, what: &str, live: &Arc<LiveJob>, ok: bool, tail: &str) -> String {
        {
            let mut jobs = self.jobs_live.lock();
            let key = (id.to_string(), what.to_string());
            if jobs.get(&key).is_some_and(|l| Arc::ptr_eq(l, live)) {
                jobs.remove(&key);
            }
        }
        let (text, any, cut) = {
            let mut o = live.out.lock();
            let text = o.end();
            (text, o.any, o.cut)
        };
        let (text, cut) = if any { (text, cut) } else { (tail.to_string(), false) };
        self.keep_text(id, head, what, ok, &text, cut).await;
        text
    }

    /// A service's `build` starts (the runtime's, docs/previews.md "Services"): followed as
    /// `…/logs?job=build:<service>` while it runs, then [`Engine::build_ended`].
    pub fn build_started(&self, id: &str, service: &str) -> (Arc<LiveJob>, code_preview::docker::Watch) {
        self.job_started(id, &format!("build:{service}"))
    }

    /// A service's `build` ended (`ok`: it exited 0 and was kept): its output kept for the head
    /// the start was at, as a job's is, and sent to the project's build drains.
    pub async fn build_ended(&self, id: &str, service: &str, head: &str, live: &Arc<LiveJob>, ok: bool, tail: &str) {
        let what = format!("build:{service}");
        let text = self.job_ended_at(id, head, &what, live, ok, tail).await;
        if let Ok(r) = self.store.row(id) {
            self.drain_job(&r.project_id, id, &what, &text).await;
        }
    }

    /// A service's output until its container went (`ok`: it had come up; a failed start, a
    /// sleep or a redeploy otherwise), as the runtime read it, for the head it started at.
    pub async fn keep_start(&self, id: &str, service: &str, head: &str, ok: bool, text: &str) {
        if !text.trim().is_empty() {
            self.keep_text(id, head, &format!("service:{service}"), ok, text, false).await;
        }
    }

    /// `text` kept, masked as its logs are, for the preview's attempt now (its failures so far,
    /// plus one). Nothing is kept when the masks can't be read.
    async fn keep_text(&self, id: &str, head: &str, what: &str, ok: bool, text: &str, cut: bool) {
        let Ok(row) = self.store.row(id) else { return };
        // Cut (at a line) before it's masked, so no value is left half there to slip past it.
        let (text, cut_now) = crate::store::output_end(text);
        let masked = match self.mask_text(id, text).await {
            Ok(m) => m,
            Err(e) => {
                warn!(preview = %id, %what, error = %e, "previews: output not kept: what it must hide couldn't be read");
                return;
            }
        };
        if let Err(e) = self.store.keep_output(id, head, row.attempts + 1, what, ok, cut || cut_now, &masked) {
            warn!(preview = %id, %what, error = %e, "previews: keeping output");
        }
    }

    /// What the preview keeps of its starts' and jobs' output, newest first.
    pub fn kept_outputs(&self, id: &str) -> Result<Vec<crate::KeptOutput>> {
        self.store.kept_outputs(id)
    }

    /// One kept output's lines (masked when it was kept): `attempt` the head's newest when not
    /// given.
    pub fn kept_lines(&self, id: &str, head: &str, attempt: Option<i64>, what: &str) -> Result<(crate::KeptOutput, Vec<String>)> {
        let (k, text) = self.store.kept_output(id, head, attempt, what)?.ok_or_else(|| Error::NotFound(format!("the preview keeps no {what} output at that head and attempt")))?;
        Ok((k, text.lines().map(str::to_string).collect()))
    }

    /// A running job's last `lines`, then its output as it comes, masked on the way out as its
    /// logs are. Ends with the job, or when the receiver is dropped.
    pub async fn follow_job(self: &Arc<Self>, id: &str, what: &str, lines: usize) -> Result<tokio::sync::mpsc::Receiver<(bool, String)>> {
        let none = || Error::NotFound(format!("no {what} is running on the preview"));
        let live = self.jobs_live.lock().get(&(id.to_string(), what.to_string())).cloned().ok_or_else(none)?;
        let (first, mut from) = {
            let o = live.out.lock();
            let tx = o.tx.as_ref().ok_or_else(none)?;
            let skip = o.lines.len().saturating_sub(lines);
            (o.lines.iter().skip(skip).cloned().collect::<Vec<_>>(), tx.subscribe())
        };
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            let Ok(first) = me.masked(&id, first).await else { return };
            for l in first {
                if tx.send((false, l)).await.is_err() {
                    return;
                }
            }
            loop {
                let got = tokio::select! {
                    got = from.recv() => got,
                    _ = tx.closed() => return,
                };
                let l = match got {
                    Ok(l) => l,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => "… (lines skipped: more came than this follower read)".into(),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                let Ok(l) = me.masked(&id, vec![l]).await else { return };
                if tx.send((false, l.into_iter().next().unwrap_or_default())).await.is_err() {
                    return;
                }
            }
        });
        Ok(rx)
    }
}
