//! The engine's side of it: one JSON request a line on a unix socket, answered in order
//! (`pg-engine/src/storage/remote.rs`).

use crate::Remote;
use crate::image::Op;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// The longest request: two paths, or the ranges of one sync.
const MAX_LINE: u64 = 64 << 10;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Call {
    Open { path: PathBuf, truncate: bool },
    Sync { id: u64, ranges: Vec<(u64, u64)> },
    SyncPath { path: PathBuf },
    SyncDir {
        #[allow(dead_code)]
        path: PathBuf,
    },
    Rename { from: PathBuf, to: PathBuf },
    Remove { path: PathBuf },
    MakeDirs { path: PathBuf },
}

#[derive(Default, Serialize)]
struct Answer {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Remote {
    /// Answer the engine on `socket` until the directory fails or is closed.
    pub async fn serve(self: Arc<Self>, socket: UnixListener) -> anyhow::Result<()> {
        let mut calls = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                conn = socket.accept() => {
                    let this = self.clone();
                    calls.spawn(async move {
                        if let Err(error) = this.answer(conn?.0).await {
                            tracing::debug!(%error, "an engine's connection ended");
                        }
                        anyhow::Ok(())
                    });
                }
                Some(_) = calls.join_next() => {}
                // Its connections stay: each call is told why it fails.
                _ = self.failed() => break,
            }
        }
        while calls.join_next().await.is_some() {}
        Ok(())
    }

    async fn answer(self: &Arc<Self>, conn: UnixStream) -> anyhow::Result<()> {
        let mut conn = BufReader::new(conn);
        let mut line = Vec::new();
        loop {
            line.clear();
            (&mut conn).take(MAX_LINE).read_until(b'\n', &mut line).await?;
            if line.is_empty() {
                return Ok(());
            }
            anyhow::ensure!(line.last() == Some(&b'\n'), "a request without an end");
            let answer = match self.call(serde_json::from_slice(&line)?).await {
                Ok(id) => Answer { id, error: None },
                Err(e) => Answer { id: None, error: Some(format!("{e:#}")) },
            };
            let mut out = serde_json::to_vec(&answer)?;
            out.push(b'\n');
            conn.write_all(&out).await?;
        }
    }

    async fn call(self: &Arc<Self>, call: Call) -> anyhow::Result<Option<u64>> {
        self.check()?;
        match call {
            Call::Open { path, truncate } => {
                let Some(rel) = self.rel(&path) else { return Ok(None) };
                let known = self.live().names.paths.get(&rel).copied();
                if let Some(id) = known.filter(|_| !truncate) {
                    return Ok(Some(id));
                }
                return self.adopt(&path, rel, !truncate).await.map(Some);
            }
            Call::Sync { id, ranges } => self.sync(id, Some(ranges)).await?,
            Call::SyncPath { path } => {
                if let Some(rel) = self.rel(&path) {
                    let known = self.live().names.paths.get(&rel).copied();
                    let id = match known {
                        Some(id) => id,
                        None => self.adopt(&path, rel, false).await?,
                    };
                    self.sync(id, None).await?;
                }
            }
            Call::SyncDir { .. } => self.flush().await?,
            Call::Rename { from, to } => match (self.rel(&from), self.rel(&to)) {
                (Some(from), Some(to)) if self.live().knows(&from) => self.live().tell(Op::Rename { from, to }),
                // A file made some other way comes in under its new name.
                (_, Some(rel)) => drop(self.adopt(&to, rel, true).await?),
                (Some(path), None) => self.live().tell(Op::Remove { path }),
                (None, None) => {}
            },
            Call::Remove { path } => {
                if let Some(path) = self.rel(&path) {
                    let mut l = self.live();
                    if l.knows(&path) {
                        l.tell(Op::Remove { path });
                    }
                }
            }
            Call::MakeDirs { path } => {
                if let Some(path) = self.rel(&path) {
                    self.live().tell(Op::Dir { path });
                }
            }
        }
        Ok(None)
    }

    /// Take in the file at `path`, new here; with what it has already (`whole`).
    async fn adopt(self: &Arc<Self>, path: &Path, rel: String, whole: bool) -> anyhow::Result<u64> {
        let meta = std::fs::metadata(path)?;
        anyhow::ensure!(meta.is_file(), "{rel} isn't a file");
        let id = self.live().create(rel, &meta);
        if whole && meta.len() > 0 {
            self.sync(id, None).await?;
        }
        Ok(id)
    }
}

impl crate::Live {
    fn knows(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        self.names.paths.contains_key(path)
            || self.names.dirs.contains(path)
            || self.names.paths.range(prefix.clone()..).next().is_some_and(|(p, _)| p.starts_with(&prefix))
    }
}
