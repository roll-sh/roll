//! A generation is a pair of seekable files, stored as verified blocks.
//! Copy the indexed clone generation into the authorization domain once:
//! its source has a much shorter lifetime than a prepared base.
use super::{BLOCK, Root, Space, Writer};
use crate::{Code, clone_packs::MAX_IDS, model::RepoRow};
use anyhow::{Context, Result, ensure};
use code_store::{ChangesetId, ClonePlan, Oid};
use roll_crypto::sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

pub(super) const COMPACT: usize = 32;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Pack {
    pub hash: Oid,
    pub tip: Oid,
    generation: String,
    pub pack: FileMap,
    pub idx: FileMap,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct FileMap {
    pub size: u64,
    sha256: String,
    pub extents: String,
}

impl FileMap {
    pub(super) async fn write(&self, space: &Space, mut file: File) -> Result<()> {
        let ids: Vec<String> = space.page(&self.extents).await?;
        let mut size = 0;
        let mut hash = Sha256::new();
        for id in ids {
            let b = space.get(&id).await?;
            hash.update(&b);
            file.write_all(&b).await?;
            size += b.len() as u64;
        }
        file.flush().await?;
        ensure!(size == self.size && hex::encode(hash.finalize()) == self.sha256, "invalid Git file");
        Ok(())
    }
}

enum Source {
    Clone(String),
    Built(File),
}

impl Writer {
    async fn git_file(&mut self, mut source: Source, size: u64, sha256: String) -> Result<FileMap> {
        ensure!(size > 0 && size <= 8 << 30, "invalid pack length");
        let mut ids = Vec::new();
        let mut hash = Sha256::new();
        let mut offset = 0;
        let mut buf = vec![0; BLOCK];
        while offset < size {
            let end = (offset + BLOCK as u64).min(size);
            let block = match &mut source {
                Source::Clone(key) => {
                    let (b, total) = self
                        .space
                        .objects
                        .get_range_sized(key, offset..end)
                        .await?
                        .context("missing clone generation")?;
                    ensure!(total == size && b.len() as u64 == end - offset, "short clone generation");
                    b
                }
                Source::Built(file) => {
                    let part = &mut buf[..(end - offset) as usize];
                    file.read_exact(part).await?;
                    bytes::Bytes::copy_from_slice(part)
                }
            };
            hash.update(&block);
            ids.push(self.put(&block).await?);
            offset = end;
        }
        ensure!(hex::encode(hash.finalize()) == sha256, "corrupt Git file");
        Ok(FileMap {
            size,
            sha256,
            extents: self.page(&ids).await?,
        })
    }

    pub(super) async fn packs(
        &mut self,
        code: &Code,
        r: &RepoRow,
        cs: ChangesetId,
        tip: Oid,
        previous: Option<&Root>,
        compact: bool,
    ) -> Result<Vec<Pack>> {
        let mut packs = Vec::new();
        if let Some(old) = previous
            && !compact
            && old.packs.len() < 2 * COMPACT
            && code.store.is_fp_ancestor(&r.id, &old.changeset, &cs)?
        {
            packs = old.packs.clone();
        } else if let Some((key, generation, head, size, d)) = code.indexed_default(r, &cs).await?
            && (!compact || head == tip)
        {
            let idx = self
                .git_file(Source::Clone(format!("{key}.idx")), d.idx_bytes, d.idx_sha256)
                .await?;
            let pack = self.git_file(Source::Clone(format!("{key}.pack")), size, d.sha256).await?;
            packs.push(Pack {
                hash: d.hash,
                tip: head,
                generation,
                pack,
                idx,
            });
        }
        let plan = if let Some(base) = packs.last() {
            if base.tip == tip {
                return Ok(packs);
            }
            let objects = code
                .store
                .objects_for_fetch(&r.id, &[tip], &[base.tip], &())
                .await?
                .into_iter()
                .map(|(oid, _)| oid)
                .collect();
            std::sync::Arc::new(ClonePlan {
                objects,
                ..Default::default()
            })
        } else {
            code.store
                .clone_plan(&r.id, &[tip], code_store::Part::whole(MAX_IDS), &())
                .await?
                .context("checkout pack limit")?
        };
        ensure!((1..=MAX_IDS).contains(&plan.objects.len()), "checkout pack limit");
        let (file, index, d) = code.checkout_pack(&r.id, &plan).await?;
        let size = file.metadata().await?.len();
        let idx = self.git_file(Source::Built(index), d.idx_bytes, d.idx_sha256).await?;
        let pack = self.git_file(Source::Built(file), size, d.sha256).await?;
        packs.push(Pack {
            hash: d.hash,
            tip,
            generation: d.hash.hex(),
            pack,
            idx,
        });
        Ok(packs)
    }
}
