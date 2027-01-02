//! A repo's files at a revision as one download (docs/code/http-api.md, "Archives"; GitHub's
//! "Download ZIP" and source archives): `GET /v1/code/repos/{owner}/{repo}/archive/{rev}.zip` or
//! `.tar.gz`, every file under `<repo>-<rev>/`.
//!
//! It streams as it's built: a blocking task walks the tree, reads each blob and writes the archive
//! into a small channel the response reads, so a large repo never sits in memory. A tree past
//! [`MAX_FILES`] or [`MAX_BYTES`] is a 413 before anything is read (clone it instead). Pushed trees
//! are hostile: a path with an empty, `.` or `..` part, a `\` or NUL, or a drive letter (`C:`) is
//! left out (an extractor on Windows reads them as directories), a path the tree repeats is there
//! once, submodules have no files here, and a symlink is a symlink entry (never followed).
//!
//! Each archive holds a blocking thread while it's built, so they're bounded: at most
//! [`MAX_BUILDING`] at once on a node, and each takes one of its caller's stream slots (the event
//! streams' limits, `Code::stream_permit`); past either, a 429 with `Retry-After`. A client that
//! stops reading for [`Config::archive_stall`](crate::Config::archive_stall) ends its download, freeing the thread.

use crate::places::Asker;
use crate::reads::walk;
use crate::{Caller, Code, Error, Result};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use code_store::{ChangesetId, EntryKind, Mode, Oid};
use std::io::Write;
use std::sync::Arc;
use tokio::sync::mpsc;

type S = State<Arc<Code>>;

/// Most files an archive holds.
pub const MAX_FILES: usize = 100_000;
/// Most bytes (before compression) an archive holds.
pub const MAX_BYTES: u64 = 2 << 30;
/// How much of the archive a chunk on the wire carries.
const CHUNK: usize = 256 << 10;
/// Archives built at once on a node.
pub const MAX_BUILDING: usize = 8;
static BUILDING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_BUILDING);

pub fn routes() -> Router<Arc<Code>> {
    Router::new().route("/v1/code/repos/{owner}/{repo}/archive/{*spec}", get(archive))
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Zip,
    TarGz,
}

struct Item {
    path: String,
    oid: Oid,
    mode: Mode,
}

/// `<rev>.zip` or `<rev>.tar.gz` (a rev may hold `/`).
fn parse(spec: &str) -> Option<(&str, Format)> {
    if let Some(rev) = spec.strip_suffix(".zip") {
        return Some((rev, Format::Zip));
    }
    spec.strip_suffix(".tar.gz").map(|rev| (rev, Format::TarGz))
}

/// Whether a folder `path` sits in is itself one of the archive's files or symlinks.
fn under_a_leaf(path: &str, leaves: &std::collections::HashSet<String>) -> bool {
    path.match_indices('/').any(|(at, _)| leaves.contains(&path[..at]))
}

/// A path an archive may hold: relative, no empty, `.` or `..` part, no `\` or NUL (Windows'
/// separator, a C string's end), and no drive letter to start it.
fn safe(path: &str) -> bool {
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    !path.is_empty() && !drive && !path.contains(['\\', '\0']) && path.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

async fn archive(State(code): S, caller: Caller, parts: axum::http::request::Parts, Path((owner, repo, spec)): Path<(String, String, String)>) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let (rev, format) = parse(&spec).ok_or_else(|| Error::Invalid("an archive is <rev>.zip or <rev>.tar.gz".into()))?;
    let cs = code.resolve_rev(&r, rev)?;
    let outside = code.outside_at(&Asker::of(&caller, &parts), &r, &cs).await?;
    // Bounded before any work: the node's builders, then the caller's slots.
    let Ok(building) = BUILDING.try_acquire() else {
        return Ok(*crate::streams::too_many(&format!("the server is building {MAX_BUILDING} archives; try again shortly")));
    };
    let slot = match code.stream_permit(crate::api::stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Ok(*resp),
    };
    let (store, repo_id) = (code.store.clone(), r.id.clone());
    let items = tokio::task::spawn_blocking(move || list(&store, &repo_id, &cs)).await.map_err(|e| Error::Internal(e.into()))??;
    // A name for the folder and the file: the repo and the rev as asked, `/` and odd characters dashed.
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' }).collect::<String>();
    let root = format!("{}-{}", clean(&r.name), clean(rev));
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    // (So it stays if whoever makes it ends before that's done.)
    let broken: Broken = Arc::new(std::sync::Mutex::new(Some(std::io::Error::other("the archive wasn't finished"))));
    let (tells, stall) = (broken.clone(), code.config.archive_stall);
    let (store, repo_id) = (code.store.clone(), r.id.clone());
    let handle = tokio::runtime::Handle::current();
    let prefix = root.clone();
    tokio::task::spawn_blocking(move || {
        // Held while the archive is written: the builder's place and the caller's slot.
        let _held = (building, slot);
        let out = Chunks { tx: tx.clone(), buf: Vec::with_capacity(CHUNK), handle: handle.clone(), stall, ended: false };
        let read = |oid: &Oid| -> std::io::Result<Bytes> {
            handle
                .block_on(store.get_blob(&repo_id, oid))
                .map_err(std::io::Error::other)?
                .ok_or_else(|| std::io::Error::other(format!("blob {oid} missing")))
        };
        let done = match format {
            Format::Zip => write_zip(out, &prefix, &items, read),
            Format::TarGz => write_tar(out, &prefix, &items, read),
        };
        // A failure mid-way ends the body with an error: the client sees a broken download, never a
        // short archive that looks whole. (It hears that once it has read what came before.)
        *tells.lock().unwrap_or_else(|e| e.into_inner()) = done.err();
        drop(tx);
    });
    let (kind, ext) = match format {
        Format::Zip => ("application/zip", "zip"),
        Format::TarGz => ("application/gzip", "tar.gz"),
    };
    let mut res = Body::from_stream(stream_of(rx, broken)).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    // As a file's answer says it: a fork's change is its author's text.
    if outside {
        h.insert(roll_auth::lockdown::OUTSIDE_HEADER, HeaderValue::from_static("true"));
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{root}.{ext}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

/// Why an archive ends before its time, once all that was made of it is read.
type Broken = Arc<std::sync::Mutex<Option<std::io::Error>>>;

fn stream_of(mut rx: mpsc::Receiver<Bytes>, broken: Broken) -> impl futures::Stream<Item = std::io::Result<Bytes>> {
    futures::stream::poll_fn(move |cx| {
        rx.poll_recv(cx).map(|chunk| chunk.map(Ok).or_else(|| broken.lock().unwrap_or_else(|e| e.into_inner()).take().map(Err)))
    })
}

/// The files to archive, or a 413 when the tree is past the limits (before any blob is read).
fn list(store: &code_store::Store, repo: &str, cs: &ChangesetId) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut bytes = 0u64;
    let mut over = false;
    let truncated = walk(store, repo, cs, MAX_FILES.saturating_mul(2), |e| {
        if over || !matches!(e.kind, EntryKind::File | EntryKind::Symlink) || !safe(&e.path) {
            return;
        }
        bytes += e.size.unwrap_or(0);
        if items.len() >= MAX_FILES || bytes > MAX_BYTES {
            over = true;
            return;
        }
        items.push(Item { path: e.path.clone(), oid: e.oid, mode: e.mode.unwrap_or(Mode::Regular) });
    })?;
    if over || truncated {
        return Err(Error::Coded(
            413,
            "archive_too_large",
            format!("This revision is past what an archive holds ({MAX_FILES} files, {} GiB): clone it instead.", MAX_BYTES >> 30),
        ));
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    // A pushed tree can repeat a name: each path once (a zip refuses a second entry of a name).
    items.dedup_by(|a, b| a.path == b.path);
    // Nothing under a file or a symlink: a tree holding `a` as a symlink and `a/x` too would let an
    // extractor that follows the link write `x` outside its folder (`Store::materialize` refuses
    // the same tree).
    let leaves: std::collections::HashSet<String> = items.iter().map(|i| i.path.clone()).collect();
    items.retain(|i| !under_a_leaf(&i.path, &leaves));
    Ok(items)
}

fn write_tar(out: Chunks, root: &str, items: &[Item], read: impl Fn(&Oid) -> std::io::Result<Bytes>) -> std::io::Result<()> {
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    tar.mode(tar::HeaderMode::Deterministic);
    for it in items {
        let data = read(&it.oid)?;
        let path = format!("{root}/{}", it.path);
        let mut h = tar::Header::new_gnu();
        if it.mode == Mode::Symlink {
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            tar.append_link(&mut h, &path, String::from_utf8_lossy(&data).as_ref())?;
        } else {
            h.set_size(data.len() as u64);
            h.set_mode(if it.mode == Mode::Executable { 0o755 } else { 0o644 });
            tar.append_data(&mut h, &path, data.as_ref())?;
        }
    }
    let mut out = tar.into_inner()?.finish()?;
    out.flush()
}

fn write_zip(out: Chunks, root: &str, items: &[Item], read: impl Fn(&Oid) -> std::io::Result<Bytes>) -> std::io::Result<()> {
    let mut zip = zip::ZipWriter::new_stream(out);
    for it in items {
        let data = read(&it.oid)?;
        let path = format!("{root}/{}", it.path);
        if it.mode == Mode::Symlink {
            zip.add_symlink(path, String::from_utf8_lossy(&data).as_ref(), zip::write::SimpleFileOptions::default()).map_err(std::io::Error::other)?;
            continue;
        }
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(if it.mode == Mode::Executable { 0o755 } else { 0o644 });
        zip.start_file(path, opts).map_err(std::io::Error::other)?;
        zip.write_all(&data)?;
    }
    let mut out = zip.finish().map_err(std::io::Error::other)?;
    out.flush()
}

/// The archive's bytes, sent to the response a chunk at a time (back-pressure: a slow client
/// slows the writer, never grows a buffer).
struct Chunks {
    tx: mpsc::Sender<Bytes>,
    buf: Vec<u8>,
    handle: tokio::runtime::Handle,
    stall: std::time::Duration,
    /// Nobody takes any more of it.
    ended: bool,
}

impl Write for Chunks {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.ended {
            return Err(std::io::Error::other("the download has ended"));
        }
        self.buf.extend_from_slice(data);
        if self.buf.len() >= CHUNK {
            self.flush()?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK)));
        let sent = self.handle.block_on(tokio::time::timeout(self.stall, self.tx.send(chunk)));
        self.ended = !matches!(sent, Ok(Ok(())));
        match sent {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(std::io::Error::other("the download was closed")),
            Err(_) => Err(std::io::Error::other("the download stalled")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{safe, under_a_leaf};

    /// A symlink `a` and a file `a/x` from one hostile tree: `a/x` stays out, so no extractor
    /// writes through the link.
    #[test]
    fn nothing_under_a_file_or_symlink() {
        let leaves = ["a", "b/c", "a/x", "b/c/d", "e/f"].iter().map(|s| s.to_string()).collect();
        let kept: Vec<&str> = ["a", "b/c", "a/x", "b/c/d", "e/f"].into_iter().filter(|p| !under_a_leaf(p, &leaves)).collect();
        assert_eq!(kept, ["a", "b/c", "e/f"]);
    }

    /// What an extractor could write outside its folder, or read as one, stays out.
    #[test]
    fn hostile_paths_stay_out() {
        for ok in ["a.txt", "src/lib.rs", "a/b.c/d", ".github/x.yml", "C"] {
            assert!(safe(ok), "{ok}");
        }
        for bad in ["", "/a", "a//b", "a/./b", "../x", "a/..", "..\\..\\x", "a\\b", "C:\\x", "c:x", "a\0b"] {
            assert!(!safe(bad), "{bad:?}");
        }
    }
}
