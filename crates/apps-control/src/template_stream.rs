//! Downloads that stream (docs/apps/README.md, "Data tab"; Heroku's Dataclips export): a query's
//! rows as CSV or JSON written as the client in the instance prints them, at most
//! [`STREAM_ROWS`] rows or [`STREAM_BYTES`] of its output, never held whole. The Data tab's
//! download, `roll apps data query --csv` and a link's read (`template_saved.rs`) run through
//! here; the Data tab's own table stays [`Apps::run_query`]'s 500 rows and 1 MiB.
//!
//! A run reads its first `head` bytes before it answers anything. One that ends there is answered
//! whole ([`Download::Whole`]): its errors are its status, its cut the `cut` field or CSV's
//! `X-Roll-Cut` header, as before. One that goes past it streams ([`Download::Streamed`]): it's
//! 200 from then on, so how it ended is its last words, never a header: JSON's `cut` field comes
//! after its rows (and `columns` with it: a MongoDB document can bring a field after the first
//! rows, so a row may be shorter than `columns`, the rest null), and a CSV that's cut ends with one
//! line starting `# roll: ` (every row's fields are quoted, so no row starts with `#`). A run
//! still takes [`TIMEOUT`] at most, the client's transfer with it; what was read by then is the
//! answer, cut `stopped`.
//!
//! The output is parsed only as far as it's whole (mysql's `--xml` row by row, mongosh's one
//! document a line), a row at most [`MAX_ROW`], and nothing is sized from what the server says.

use crate::runtime::VolumeStream;
use crate::template::Template;
use crate::template_data::{Answer, Cut, Format, MAX_BYTES, MAX_ROWS, MONGO_QUERY, MYSQL, TIMEOUT, csv_row, mysql_xml};
use crate::{Apps, Error, Result};
use bytes::Bytes;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot};

/// The most rows a download holds (its `limit`, by default all of them up to this).
pub const STREAM_ROWS: usize = 50_000;
/// The most of the client's output a download reads.
pub const STREAM_BYTES: usize = 50 << 20;
/// The longest row read: one longer cuts the download there (`bytes`).
pub const MAX_ROW: usize = 16 << 20;
/// What the Data tab's download reads before it answers: the interactive answer's cap, so one
/// that fits it is answered whole, with its cut in a header.
pub const HEAD: usize = MAX_BYTES;

/// What a download answers.
pub enum Download {
    /// It ended within its head: the whole answer, as [`Apps::run_query`]'s is.
    Whole(Answer),
    Streamed(Streamed),
}

/// A download past its head: the rows still coming from the run.
pub struct Streamed {
    pub template: &'static str,
    pub limit: usize,
    /// The columns of the rows read so far (MongoDB's can grow).
    pub columns: Vec<String>,
    began: Instant,
    rx: mpsc::Receiver<Piece>,
}

enum Piece {
    Rows(Vec<Vec<Value>>),
    /// MongoDB's columns, grown by a document's new field (sent before the rows that have it).
    Columns(Vec<String>),
    End { cut: Option<Cut>, took_ms: u64 },
}

/// What a read of the client's output gave.
enum Read {
    /// The rows it completed (none, yet, for a long one).
    Rows(Vec<Vec<Value>>),
    /// The output ended.
    End,
    /// Past [`STREAM_BYTES`], or a row past [`MAX_ROW`]: the rows before it are the answer.
    Over,
}

/// Rows from the client's output as it comes.
struct RowReader {
    template: Template,
    src: VolumeStream,
    pending: Vec<u8>,
    columns: Vec<String>,
    /// The output read so far.
    read: usize,
    over: bool,
    buf: Vec<u8>,
}

impl RowReader {
    fn new(template: Template, src: VolumeStream) -> RowReader {
        RowReader { template, src, pending: Vec::new(), columns: Vec::new(), read: 0, over: false, buf: vec![0; 64 << 10] }
    }

    async fn next(&mut self) -> Read {
        if self.over {
            return Read::Over;
        }
        let n = match self.src.read(&mut self.buf).await {
            Ok(0) | Err(_) => return self.end(),
            Ok(n) => n,
        };
        let room = STREAM_BYTES.saturating_sub(self.read);
        self.read += n;
        let from = self.pending.len().saturating_sub(8);
        self.pending.extend_from_slice(&self.buf[..n.min(room)]);
        self.over = n > room;
        let rows = self.complete(from);
        if self.pending.len() > MAX_ROW {
            self.over = true;
        }
        Read::Rows(rows)
    }

    /// The output ended: MongoDB's last document, if it had no line break after it.
    fn end(&mut self) -> Read {
        if self.template == Template::Mongodb && !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            let line = String::from_utf8_lossy(&line);
            if !line.trim().is_empty() {
                let row = mongo_row(&mut self.columns, line.trim());
                return Read::Rows(vec![row]);
            }
        }
        Read::End
    }

    /// The rows that `pending` now holds whole (searching from `from`, what was new), taken out of
    /// it.
    fn complete(&mut self, from: usize) -> Vec<Vec<Value>> {
        let mark: &[u8] = if self.template == Template::Mysql { b"</row>" } else { b"\n" };
        let Some(end) = self.pending[from..].windows(mark.len()).rposition(|w| w == mark).map(|i| from + i + mark.len()) else { return Vec::new() };
        let whole: Vec<u8> = self.pending.drain(..end).collect();
        match self.template {
            Template::Mysql => {
                // A `</row>` is always a tag: mysql escapes `<` in a field's text.
                let (columns, rows, _) = mysql_xml(&whole, usize::MAX);
                if self.columns.is_empty() {
                    self.columns = columns;
                }
                rows
            }
            _ => {
                let text = String::from_utf8_lossy(&whole);
                text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| mongo_row(&mut self.columns, l)).collect()
            }
        }
    }
}

/// A MongoDB document as a row of `columns`, which grow by its fields it hasn't yet (in the order
/// they first come); a field it hasn't is null. A line that isn't a document is one `value`.
fn mongo_row(columns: &mut Vec<String>, line: &str) -> Vec<Value> {
    let mut d = match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(m)) => m,
        Ok(v) => Map::from_iter([("value".to_string(), v)]),
        Err(_) => Map::from_iter([("value".to_string(), Value::String(line.to_string()))]),
    };
    for k in d.keys() {
        if !columns.contains(k) {
            columns.push(k.clone());
        }
    }
    columns.iter().map(|c| d.remove(c).unwrap_or(Value::Null)).collect()
}

/// How a run's head ended.
enum Head {
    /// The output ended.
    End,
    /// It was cut there.
    Cut(Cut),
    /// It goes on past the head.
    Full,
}

impl Apps {
    /// `query` run as a download in `env`'s live instance as [`crate::template::READER`]: at most
    /// `limit` rows ([`STREAM_ROWS`] at most) and [`STREAM_BYTES`] of output, its first `head`
    /// bytes read before it answers. Audited as [`Apps::run_query`]'s are, once it ends (a stream's
    /// rows counted as sent). `hold` lives as long as the run does, whether or not anyone still
    /// reads it (a link's one-at-a-time slot).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream_query(self: &Arc<Self>, service: &str, env: &str, query: &str, limit: usize, head: usize, actor: Option<String>, more: Vec<(&'static str, Value)>, hold: Box<dyn Send>) -> Result<Download> {
        if !(1..=STREAM_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{STREAM_ROWS} for a download")));
        }
        let (t, query) = self.checked_query(service, query).await?;
        let reader = self.reader(service, env, t).await?;
        let target = self.data_target(service, env).await?;
        let (lim, max) = (limit.to_string(), (STREAM_BYTES + 1).to_string());
        let vars = [("ROLL_QUERY", query.as_str()), ("ROLL_LIMIT", lim.as_str()), ("ROLL_MAX", max.as_str()), ("ROLL_READ_PASSWORD", reader.as_str())];
        let command = if t == Template::Mysql { MYSQL } else { MONGO_QUERY };
        let (sid, eid) = (service.to_string(), env.to_string());
        let audited = move |me: &Arc<Apps>, data: Value| {
            let (me, service, env, actor, more) = (me.clone(), sid.clone(), eid.clone(), actor.clone(), more.clone());
            async move {
                let mut data = data;
                for (k, v) in more {
                    data[k] = v;
                }
                me.audit("template.queried", &service, &env, actor, data).await;
            }
        };
        let began = Instant::now();
        let ran = match self.deps.runtime.exec_stream_env(&target.instance, command, &vars, TIMEOUT, STREAM_BYTES + 1).await {
            Ok(r) => r,
            Err(e) => {
                audited(self, json!({ "template": t.name(), "failed": true })).await;
                return Err(Error::Conflict(format!("the query didn't run: {e:#}")));
            }
        };
        let (commit, committed) = oneshot::channel::<Result<Download>>();
        let me = self.clone();
        tokio::spawn(async move {
            let (_hold, _target) = (hold, target);
            let (mut rr, mut ended) = (RowReader::new(t, ran.stdout), Some(ran.ended));
            let mut rows: Vec<Vec<Value>> = Vec::new();
            let head = loop {
                match rr.next().await {
                    Read::Rows(r) => {
                        rows.extend(r);
                        if rows.len() > limit {
                            break Head::Cut(Cut::Rows);
                        }
                        if rr.read >= head {
                            break Head::Full;
                        }
                    }
                    Read::Over => break Head::Cut(Cut::Bytes),
                    Read::End => break Head::End,
                }
            };
            let cut = match head {
                Head::Full => None,
                Head::Cut(c) => Some(c),
                Head::End => {
                    let (code, stderr) = ended.take().expect("read once").await;
                    if let Err(e) = crate::template_data::client_ended(code, &stderr, false) {
                        audited(&me, json!({ "template": t.name(), "failed": true })).await;
                        let _ = commit.send(Err(e));
                        return;
                    }
                    None
                }
            };
            if !matches!(head, Head::Full) {
                rows.truncate(limit);
                let width = rr.columns.len();
                for r in &mut rows {
                    r.resize(width, Value::Null);
                }
                audited(&me, json!({ "template": t.name(), "rows": rows.len(), "cut": cut, "failed": false })).await;
                let _ = commit.send(Ok(Download::Whole(Answer { template: t.name(), columns: rr.columns, rows, cut, limit, took_ms: began.elapsed().as_millis() as u64 })));
                return;
            }
            let (tx, rx) = mpsc::channel(16);
            if commit.send(Ok(Download::Streamed(Streamed { template: t.name(), limit, columns: rr.columns.clone(), began, rx }))).is_err() {
                audited(&me, json!({ "template": t.name(), "rows": 0, "cut": Cut::Stopped, "failed": false })).await;
                return;
            }
            // The client's transfer is in the run's time: past it, what was sent is the answer.
            let deadline = tokio::time::Instant::from_std(began) + TIMEOUT;
            let send = |p: Piece| {
                let tx = tx.clone();
                async move { matches!(tokio::time::timeout_at(deadline, tx.send(p)).await, Ok(Ok(()))) }
            };
            let (mut sent, mut width) = (rows.len(), rr.columns.len());
            let mut cut = if send(Piece::Rows(rows)).await { None } else { Some(Cut::Stopped) };
            while cut.is_none() {
                match rr.next().await {
                    Read::Rows(mut r) => {
                        if r.is_empty() {
                            continue;
                        }
                        if rr.columns.len() != width {
                            width = rr.columns.len();
                            if !send(Piece::Columns(rr.columns.clone())).await {
                                cut = Some(Cut::Stopped);
                                break;
                            }
                        }
                        if sent + r.len() > limit {
                            r.truncate(limit - sent);
                            cut = Some(Cut::Rows);
                        }
                        sent += r.len();
                        if !r.is_empty() && !send(Piece::Rows(r)).await {
                            cut = Some(Cut::Stopped);
                        }
                    }
                    Read::Over => cut = Some(Cut::Bytes),
                    Read::End => {
                        let (code, stderr) = ended.take().expect("read once").await;
                        if crate::template_data::client_ended(code, &stderr, false).is_err() {
                            cut = Some(Cut::Stopped);
                        }
                        break;
                    }
                }
            }
            send(Piece::End { cut, took_ms: began.elapsed().as_millis() as u64 }).await;
            audited(&me, json!({ "template": t.name(), "rows": sent, "cut": cut, "failed": false })).await;
        });
        committed.await.map_err(|_| Error::Internal("a download's run stopped".into()))?
    }
}

impl Streamed {
    /// Its first rows as the Data tab's answer: at most `most` and [`MAX_BYTES`] (a link read
    /// without `format`). The rest is left unread, which ends the run.
    pub async fn first(mut self, most: usize) -> Answer {
        let (mut rows, mut cut) = (Vec::new(), None);
        while cut.is_none() {
            match self.rx.recv().await {
                Some(Piece::Rows(r)) => {
                    rows.extend(r);
                    if rows.len() > most {
                        cut = Some(Cut::Rows);
                    }
                }
                Some(Piece::Columns(c)) => self.columns = c,
                Some(Piece::End { cut: c, .. }) => {
                    cut = c;
                    break;
                }
                None => cut = Some(Cut::Stopped),
            }
        }
        let width = self.columns.len();
        for r in &mut rows {
            r.resize(width, Value::Null);
        }
        let answer = Answer { template: self.template, columns: self.columns, rows, cut, limit: most, took_ms: self.began.elapsed().as_millis() as u64 };
        interactive(answer, most)
    }

    /// The rows as a file, written as they come.
    pub fn body(self, f: Format) -> impl futures::Stream<Item = std::result::Result<Bytes, std::convert::Infallible>> + Send {
        let out = Out { s: self, f, width: 0, left_out: Vec::new(), first: true, started: false, done: false };
        futures::stream::unfold(out, |mut o| async move {
            let chunk = o.next().await?;
            Some((Ok(Bytes::from(chunk)), o))
        })
    }
}

/// `a` as the Data tab's answer: at most `most` rows and [`MAX_BYTES`] of them as JSON, saying
/// which cut it (or the cut it had).
pub fn interactive(mut a: Answer, most: usize) -> Answer {
    let most = most.min(MAX_ROWS);
    let mut size = 0;
    let mut keep = 0;
    for r in &a.rows {
        if keep == most {
            a.cut = Some(Cut::Rows);
            break;
        }
        size += serde_json::to_string(r).map_or(0, |s| s.len() + 1);
        if size > MAX_BYTES {
            a.cut = Some(Cut::Bytes);
            break;
        }
        keep += 1;
    }
    a.rows.truncate(keep);
    a.limit = most;
    a
}

/// A streamed file being written.
struct Out {
    s: Streamed,
    f: Format,
    /// CSV's columns: those it started with (its header).
    width: usize,
    /// CSV: MongoDB fields that came after its header.
    left_out: Vec<String>,
    first: bool,
    started: bool,
    done: bool,
}

impl Out {
    async fn next(&mut self) -> Option<String> {
        if self.done {
            return None;
        }
        let mut out = String::new();
        if !self.started {
            self.started = true;
            match self.f {
                Format::Csv => {
                    self.width = self.s.columns.len();
                    let header: Vec<Value> = self.s.columns.iter().map(|c| Value::String(c.clone())).collect();
                    csv_row(&mut out, &header);
                }
                Format::Json => out.push_str(&format!("{{\"template\":{},\"limit\":{},\"rows\":[", json!(self.s.template), self.s.limit)),
            }
            return Some(out);
        }
        let mut pieces = Vec::new();
        if self.s.rx.recv_many(&mut pieces, 32).await == 0 {
            self.end(&mut out, Some(Cut::Stopped), self.s.began.elapsed().as_millis() as u64);
            return Some(out);
        }
        for p in pieces {
            match p {
                Piece::Rows(rows) => {
                    for mut r in rows {
                        match self.f {
                            Format::Csv => {
                                r.resize(self.width, Value::Null);
                                csv_row(&mut out, &r);
                            }
                            Format::Json => {
                                if !std::mem::take(&mut self.first) {
                                    out.push(',');
                                }
                                out.push_str(&serde_json::to_string(&r).unwrap_or_else(|_| "[]".into()));
                            }
                        }
                    }
                }
                Piece::Columns(c) => {
                    if self.f == Format::Csv {
                        for name in c.iter().skip(self.width) {
                            if !self.left_out.contains(name) && self.left_out.len() < 20 {
                                self.left_out.push(name.clone());
                            }
                        }
                    }
                    self.s.columns = c;
                }
                Piece::End { cut, took_ms } => {
                    self.end(&mut out, cut, took_ms);
                    break;
                }
            }
        }
        Some(out)
    }

    /// The file's end: JSON's columns and cut; a CSV's `# roll: ` line, when it was cut or left a
    /// field out.
    fn end(&mut self, out: &mut String, cut: Option<Cut>, took_ms: u64) {
        self.done = true;
        match self.f {
            Format::Json => out.push_str(&format!("],\"columns\":{},\"cut\":{},\"took_ms\":{took_ms}}}", json!(self.s.columns), json!(cut))),
            Format::Csv => {
                let why = match cut {
                    Some(Cut::Rows) => Some(format!("cut at {} rows: there are more", self.s.limit)),
                    Some(Cut::Bytes) => Some(format!("cut at {} MiB of output (or a row past {} MiB): there are more", STREAM_BYTES >> 20, MAX_ROW >> 20)),
                    Some(Cut::Stopped) => Some(format!("the query stopped before its end (it ran past {} s, or failed): the rows read by then", TIMEOUT.as_secs())),
                    None => None,
                };
                let fields = (!self.left_out.is_empty()).then(|| format!("fields that came after the first rows aren't in this file: {}", self.left_out.join(", ")));
                let words: Vec<String> = why.into_iter().chain(fields).collect();
                if !words.is_empty() {
                    out.push_str(&format!("# roll: {}\r\n", words.join("; ")));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    fn reader(t: Template, out: &str) -> RowReader {
        RowReader::new(t, Box::new(std::io::Cursor::new(out.as_bytes().to_vec())))
    }

    #[tokio::test]
    async fn rows_are_read_as_they_complete_and_written_as_they_come() {
        let mut xml = String::from("<?xml version=\"1.0\"?>\n<resultset statement=\"q\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n");
        for i in 0..5000 {
            xml.push_str(&format!("  <row>\n\t<field name=\"id\">{i}</field>\n\t<field name=\"note\" xsi:nil=\"true\" />\n  </row>\n"));
        }
        xml.push_str("</resultset>\n");
        let mut rr = reader(Template::Mysql, &xml);
        rr.buf = vec![0; 7];
        let mut rows = Vec::new();
        loop {
            match rr.next().await {
                Read::Rows(r) => rows.extend(r),
                Read::End => break,
                Read::Over => panic!("not over"),
            }
        }
        assert_eq!((rr.columns.clone(), rows.len(), &rows[4999]), (vec!["id".to_string(), "note".to_string()], 5000, &vec![json!("4999"), Value::Null]));
        // MongoDB's columns grow; a CSV keeps its header's and says what it left out, JSON's come last.
        let mut rr = reader(Template::Mongodb, "{\"a\":1}\n{\"a\":2,\"b\":\"=x\"}");
        let (Read::Rows(first), Read::Rows(last)) = (rr.next().await, rr.next().await) else { panic!("rows") };
        assert_eq!((first, last), (vec![vec![json!(1)]], vec![vec![json!(2), json!("=x")]]));
        let file = |f: Format| async move {
            let (tx, rx) = mpsc::channel(4);
            tx.send(Piece::Rows(vec![vec![json!(1)]])).await.unwrap();
            tx.send(Piece::Columns(vec!["a".into(), "b".into()])).await.unwrap();
            tx.send(Piece::Rows(vec![vec![json!(2), json!("=x")]])).await.unwrap();
            tx.send(Piece::End { cut: Some(Cut::Rows), took_ms: 3 }).await.unwrap();
            let s = Streamed { template: "mongodb", limit: 2, columns: vec!["a".into()], began: Instant::now(), rx };
            s.body(f).map(|c| String::from_utf8(c.unwrap().to_vec()).unwrap()).collect::<String>().await
        };
        assert_eq!(file(Format::Csv).await, "\"a\"\r\n\"1\"\r\n\"2\"\r\n# roll: cut at 2 rows: there are more; fields that came after the first rows aren't in this file: b\r\n");
        let j: Value = serde_json::from_str(&file(Format::Json).await).unwrap();
        assert_eq!(j, json!({ "template": "mongodb", "limit": 2, "rows": [[1], [2, "=x"]], "columns": ["a", "b"], "cut": "rows", "took_ms": 3 }));
    }
}
