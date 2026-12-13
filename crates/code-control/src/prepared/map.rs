//! Each directory is a bounded radix tree over name hashes. Splitting one
//! bucket never shifts later entries. The Git tree id on an edge is also
//! the proof that a whole directory can be shared across arbitrary moves.
use super::{BLOCK, Space, Writer};
use anyhow::{Context, Result, ensure};
use code_store::{Kind, Mode, Oid, Store, git};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

const DEPTH: usize = 64;
const LEVELS: usize = 8;
const LEAF: usize = 48;
const SMALL: usize = 32 << 10;
const MAX_ENTRIES: usize = 1_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub oid: Oid,
    pub mode: Option<Mode>,
    pub size: u64,
    pub(super) data: Data,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Data {
    Directory(String),
    Gitlink,
    Slice { chunk: String, start: usize },
    Blocks(String),
}

#[derive(Serialize, Deserialize)]
enum Page {
    Entries(Vec<Entry>),
    Branch(BTreeMap<u8, String>),
}

fn bucket(name: &str, level: usize) -> u8 {
    use roll_crypto::sha2::{Digest, Sha256};
    Sha256::digest(name.as_bytes())[level] & 15
}

fn valid(name: &str) -> Result<()> {
    code_store::path::validate_component(name)?;
    // Reject NTFS short names, streams, trailing dots/spaces and HFS
    // ignorable characters before a path can enter the index seed.
    let alias = name
        .chars()
        .filter(|c| {
            !matches!(*c,
                '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
            )
        })
        .collect::<String>()
        .to_ascii_lowercase();
    ensure!(
        name.len() <= 255
            && !name.contains(['\\', ':'])
            && !name.ends_with([' ', '.'])
            && !matches!(alias.trim_end_matches([' ', '.']), "" | ".git")
            && !alias.starts_with("git~"),
        "unsafe checkout name"
    );
    Ok(())
}

impl Space {
    async fn entries(&self, root: &str, name: Option<&str>, seen: &mut HashSet<String>) -> Result<Vec<Entry>> {
        let mut pages = vec![(root.to_owned(), 0)];
        let mut entries = Vec::new();
        while let Some((id, level)) = pages.pop() {
            ensure!(level <= LEVELS, "checkout page depth");
            seen.insert(id.clone());
            match self.page(&id).await? {
                Page::Entries(rows) => {
                    ensure!(
                        rows.len() <= LEAF && entries.len() + rows.len() <= MAX_ENTRIES,
                        "checkout entry limit"
                    );
                    for e in rows {
                        valid(&e.name)?;
                        if name.is_none_or(|n| n == e.name) {
                            entries.push(e)
                        }
                    }
                }
                Page::Branch(next) => {
                    ensure!(level < LEVELS && next.len() <= 16, "invalid directory page");
                    for (n, id) in next {
                        if name.is_none_or(|v| bucket(v, level) == n) {
                            pages.push((id, level + 1))
                        }
                    }
                }
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        ensure!(entries.windows(2).all(|p| p[0].name != p[1].name), "duplicate checkout entry");
        Ok(entries)
    }

    pub(super) async fn list(&self, root: &str) -> Result<Vec<Entry>> {
        self.entries(root, None, &mut HashSet::new()).await
    }

    pub(super) async fn lookup(&self, root: &str, path: &str) -> Result<Option<Entry>> {
        let path = code_store::RepoPath::new(path)?;
        let mut dir = root.to_owned();
        let mut parts = path.components().peekable();
        while let Some(name) = parts.next() {
            valid(name)?;
            let Some(entry) = self.entries(&dir, Some(name), &mut HashSet::new()).await?.pop() else {
                return Ok(None);
            };
            if parts.peek().is_none() {
                return Ok(Some(entry));
            }
            let Data::Directory(next) = entry.data else { return Ok(None) };
            dir = next;
        }
        Ok(None)
    }

    pub(super) async fn range(&self, entry: &Entry, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len as u64).min(entry.size);
        ensure!(
            entry.size <= 100 << 20 && matches!(entry.data, Data::Slice { .. } | Data::Blocks(_)),
            "not a file"
        );
        if offset >= end {
            return Ok(Vec::new());
        }
        match &entry.data {
            Data::Slice { chunk, start } => {
                let b = self.get(chunk).await?;
                ensure!(*start <= b.len() && entry.size as usize <= b.len() - start, "bad extent");
                Ok(b[start + offset as usize..start + end as usize].to_vec())
            }
            Data::Blocks(page) => self.blocks(page, entry.size, offset, len).await,
            _ => anyhow::bail!("not a file"),
        }
    }

    pub(super) async fn blocks(&self, page: &str, size: u64, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len as u64).min(size);
        if offset >= end {
            return Ok(Vec::new());
        }
        let size = usize::try_from(size)?;
        let ids: Vec<String> = self.page(page).await?;
        ensure!(ids.len() == size.div_ceil(BLOCK), "bad extent count");
        let mut out = Vec::new();
        for (i, id) in ids
            .iter()
            .enumerate()
            .take((end as usize).div_ceil(BLOCK))
            .skip(offset as usize / BLOCK)
        {
            let block = self.get(id).await?;
            let at = i * BLOCK;
            ensure!(block.len() == BLOCK.min(size - at), "short extent");
            out.extend_from_slice(&block[(offset as usize).saturating_sub(at)..block.len().min(end as usize - at)]);
        }
        Ok(out)
    }
}

impl Writer {
    async fn directory(&mut self, entries: Vec<Entry>, level: usize) -> Result<String> {
        if entries.len() <= LEAF {
            return self.page(&Page::Entries(entries)).await;
        }
        ensure!(level < LEVELS, "checkout bucket overflow");
        let mut buckets = BTreeMap::<u8, Vec<Entry>>::new();
        for entry in entries {
            buckets.entry(bucket(&entry.name, level)).or_default().push(entry)
        }
        let mut next = BTreeMap::new();
        for (n, rows) in buckets {
            next.insert(n, Box::pin(self.directory(rows, level + 1)).await?);
        }
        self.page(&Page::Branch(next)).await
    }

    async fn flush_files(&mut self, rows: &mut Vec<Entry>, files: &mut Vec<Entry>, data: &mut Vec<u8>) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let chunk = self.put(data).await?;
        for mut entry in files.drain(..) {
            if let Data::Slice { chunk: id, .. } = &mut entry.data {
                *id = chunk.clone()
            }
            rows.push(entry);
        }
        data.clear();
        Ok(())
    }

    pub(super) async fn tree(&mut self, store: &Store, tree: Oid, old: Option<&str>, depth: usize, path_len: usize) -> Result<String> {
        ensure!(depth <= DEPTH, "checkout nesting limit");
        let repo = self.space.domain.repo.clone();
        let (kind, bytes) = store.git_object(&repo, &tree).await?.context("missing tree")?;
        ensure!(kind == Kind::Tree && Oid::hash_object("tree", &bytes) == tree, "invalid tree");
        let entries = git::parse_tree(&bytes)?;
        ensure!(depth == 0 || !entries.is_empty(), "empty subtree has no Git index representation");
        ensure!(
            entries
                .windows(2)
                .all(|p| git::entry_cmp(&p[0].name, p[0].is_tree(), &p[1].name, p[1].is_tree()).is_lt()),
            "unsorted Git tree"
        );
        self.entries += entries.len();
        ensure!(self.entries <= MAX_ENTRIES, "checkout tree too large");
        let mut names = HashSet::new();
        for e in &entries {
            valid(e.name())?;
            ensure!(
                path_len + e.name.len() <= 4096 && names.insert(e.name().to_lowercase()),
                "duplicate or overlong checkout path"
            );
            ensure!(
                e.mode.as_ref() == git::TREE_MODE || e.file_mode().is_some_and(|m| m.git() == e.mode.as_ref()),
                "unsupported mode"
            );
            ensure!(
                !(e.file_mode() == Some(Mode::Symlink) && e.name().eq_ignore_ascii_case(".gitmodules")),
                "unsafe submodule link"
            );
        }
        let mut before = BTreeMap::new();
        if let Some(id) = old {
            for e in self.space.entries(id, None, &mut self.known).await? {
                before.insert(e.name.clone(), e);
            }
        }
        // On a rewrite even a neighbour's old slice could carry removed
        // bytes. Repack just those groups with a missing or changed member.
        let mut dirty = HashSet::new();
        {
            let live = entries
                .iter()
                .filter(|e| matches!(e.file_mode(), Some(Mode::Regular | Mode::Executable | Mode::Symlink)))
                .map(|e| (e.name(), e.oid))
                .collect::<BTreeMap<_, _>>();
            for e in before.values() {
                if let Data::Slice { chunk, .. } = &e.data
                    && live.get(e.name.as_str()) != Some(&e.oid)
                {
                    dirty.insert(chunk.clone());
                }
            }
        }
        let mut rows = Vec::new();
        let (mut files, mut data) = (Vec::new(), Vec::new());
        let mut blobs = Vec::new();
        for e in entries {
            let prev = before.get(e.name());
            let mode = e.file_mode();
            if let Some(p) = prev
                && p.oid == e.oid
                && p.mode == mode
                && !matches!(&p.data, Data::Slice { chunk, .. } if dirty.contains(chunk))
            {
                rows.push(p.clone());
                continue;
            }
            let name = e.name().to_owned();
            let content = match mode {
                None => {
                    let base = match prev {
                        Some(Entry {
                            data: Data::Directory(id), ..
                        }) => Some(id.as_str()),
                        _ => None,
                    };
                    Data::Directory(Box::pin(self.tree(store, e.oid, base, depth + 1, path_len + name.len() + 1)).await?)
                }
                Some(Mode::Gitlink) => Data::Gitlink,
                Some(_) => {
                    blobs.push(e);
                    continue;
                }
            };
            rows.push(Entry {
                name,
                oid: e.oid,
                mode,
                size: 0,
                data: content,
            });
        }
        // Batch blob membership and loads just like the packer. Keep small
        // neighbours together, separately from bulk blobs and metadata.
        let ids = blobs.iter().map(|e| e.oid).collect::<Vec<_>>();
        let mut pending = blobs.into_iter();
        use futures::StreamExt;
        let mut batches = store.git_batches(&repo, &ids);
        while let Some(batch) = batches.next().await {
            for (kind, b) in batch? {
                let e = pending.next().context("unexpected blob")?;
                ensure!(kind == Kind::Blob && Oid::hash_object("blob", &b) == e.oid, "invalid blob");
                if e.file_mode() == Some(Mode::Symlink) {
                    ensure!(
                        b.len() <= 4096 && !b.contains(&0) && std::str::from_utf8(&b).is_ok(),
                        "unsupported link"
                    )
                }
                if data.len() + b.len() > 64 << 10 {
                    self.flush_files(&mut rows, &mut files, &mut data).await?;
                }
                let mut row = Entry {
                    name: e.name().into(),
                    oid: e.oid,
                    mode: e.file_mode(),
                    size: b.len() as u64,
                    data: Data::Slice {
                        chunk: String::new(),
                        start: data.len(),
                    },
                };
                if b.len() <= SMALL {
                    data.extend_from_slice(&b);
                    files.push(row);
                } else {
                    if let Some(Entry {
                        data: Data::Blocks(page), ..
                    }) = before.get(e.name())
                    {
                        self.known.extend(self.space.page::<Vec<String>>(page).await?);
                    }
                    let mut blocks = Vec::new();
                    for block in b.chunks(BLOCK) {
                        blocks.push(self.put(block).await?);
                    }
                    row.data = Data::Blocks(self.page(&blocks).await?);
                    rows.push(row);
                }
            }
        }
        ensure!(pending.next().is_none(), "missing checkout blob");
        self.flush_files(&mut rows, &mut files, &mut data).await?;
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        self.directory(rows, 0).await
    }
}
