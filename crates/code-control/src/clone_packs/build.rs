//! Git runs against a private object database, never a checkout. Only object ids
//! go into commands. No inherited repository, templates, config, hooks or refs.

use super::{Download, Generation, Pack, RECORD, prefix};
use crate::{Code, git::kind_to_git};
use anyhow::{Context, ensure};
use code_git::pack::Writer;
use code_store::{ClonePlan, Oid};
use futures::StreamExt;
use roll_crypto::sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Stdio,
};
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter},
    process::{Child, Command},
};

pub(crate) fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Git otherwise maps the entire inflated input pack on 64-bit nodes.
        .args(["-c", "core.packedGitLimit=64m", "-c", "core.packedGitWindowSize=16m"])
        .args([
            "-c",
            "core.deltaBaseCacheLimit=32m",
            "-c",
            "pack.deltaCacheSize=32m",
            "-c",
            "pack.threads=1",
        ]);
    cmd
}

async fn finish(mut child: Child, op: &str) -> anyhow::Result<()> {
    let status = child.wait().await?;
    ensure!(status.success(), "git {op} failed ({status})");
    Ok(())
}

impl Code {
    pub(super) async fn build_packs(
        &self,
        repo: &str,
        path: &str,
        tips: &[Oid],
        plan: &ClonePlan,
        snapshot: &ClonePlan,
        old: Option<&Generation>,
    ) -> anyhow::Result<(Pack, Option<Pack>, Pack)> {
        let temp = private_repo().await?;
        let dir = temp.path();
        let lease = std::sync::Arc::new(self.git_budget.lease());
        // Two-thread verify-pack peaked at 485 MiB on roll's 158k objects.
        // Reserve that working set plus the plan, index and lookup tables.
        lease.charge((512 << 20) + plan.objects.len() as u64 * 192).await?;
        let mut missing = plan.objects.iter().copied().collect::<HashSet<_>>();
        if let Some(g) = old {
            // Re-seed in windows so index-pack backpressure can't time out a
            // large GET. Verify its checksum before relying on its ids.
            let key = format!("{}/{}/full", prefix(repo), g.id);
            if let Some(ids) = self.objects.get(&format!("{key}.ids")).await?
                && g.full.count <= super::MAX_IDS
                && ids.len() == g.full.count * RECORD
                && let Some(mut stream) = self
                    .pack_range(format!("{key}.pack"), 0..g.full.bytes, g.full.bytes, &lease)
                    .await?
            {
                let mut child = index(dir)?;
                let mut input = child.stdin.take().unwrap();
                while let Some(chunk) = stream.next().await {
                    input.write_all(&chunk?).await?;
                }
                drop(input);
                if finish(child, "index-pack").await.is_ok() {
                    for row in ids.as_chunks::<RECORD>().0 {
                        missing.remove(&Oid::from_bytes(&row[..20]).unwrap());
                    }
                }
            }
        }
        let missing: Vec<_> = plan.objects.iter().filter(|id| missing.contains(*id)).copied().collect();
        if !missing.is_empty() {
            self.seed(dir, repo, &missing, None).await?;
        }

        let default = if tips.len() == 1 {
            None
        } else {
            let main = self
                .store
                .clone_plan(repo, &tips[..1], code_store::Part::whole(super::MAX_IDS), &())
                .await?
                .context("no default branch plan")?;
            list_objects(dir, &tips[..1], &main, false).await?;
            Some(self.pack(dir, path, "default", &main).await?)
        };
        list_objects(dir, tips, plan, false).await?;
        let full = self.pack(dir, path, "full", plan).await?;
        list_objects(dir, &tips[..1], snapshot, true).await?;
        let snapshot = self.pack(dir, path, "snapshot", snapshot).await?;
        Ok((full, default, snapshot))
    }

    async fn pack(&self, dir: &Path, path: &str, name: &str, plan: &ClonePlan) -> anyhow::Result<Pack> {
        let (mut pack, mut idx, download, ids) = self.verified_pack(dir, name, plan).await?;
        let key = format!("{path}/{name}");
        let bytes = pack.metadata().await?.len();
        let idx_bytes = download.idx_bytes;
        ensure!(
            self.objects.upload(&format!("{key}.idx"), &mut idx).await? == idx_bytes,
            "short index upload"
        );
        ensure!(
            self.objects.upload(&format!("{key}.pack"), &mut pack).await? == bytes,
            "short upload"
        );
        self.objects.put(&format!("{key}.ids"), ids.into()).await?;
        Ok(Pack {
            bytes,
            count: plan.objects.len(),
            download: Some(download),
        })
    }

    /// Build a complete Git pack and v2 index for exactly these ids. This
    /// works even for a gap with parents in an earlier generation.
    pub(crate) async fn checkout_pack(&self, repo: &str, plan: &ClonePlan) -> anyhow::Result<(File, File, Download)> {
        let temp = private_repo().await?;
        let dir = temp.path();
        let mut hints = plan.objects.iter().map(|id| (*id, 0u64)).collect::<HashMap<_, _>>();
        self.seed(dir, repo, &plan.objects, Some(&mut hints)).await?;
        let mut list = BufWriter::new(File::create(dir.join("all")).await?);
        for id in &plan.objects {
            list.write_all(format!("{id} {:016x}\n", hints[id]).as_bytes()).await?;
        }
        list.flush().await?;
        let (pack, idx, download, _) = self.verified_pack(dir, "checkout", plan).await?;
        Ok((pack, idx, download))
    }

    async fn verified_pack(&self, dir: &Path, name: &str, plan: &ClonePlan) -> anyhow::Result<(File, File, Download, Vec<u8>)> {
        // REF_DELTA survives omission of unrelated entries. The reader checks
        // that each delta base is present before including a dependent entry.
        let result = pack_objects(dir)
            .arg(name)
            .stdin(std::fs::File::open(dir.join("all"))?)
            .stdout(Stdio::piped())
            .output()
            .await?;
        ensure!(result.status.success(), "git pack-objects failed");
        let hash: Oid = std::str::from_utf8(&result.stdout)?.trim().parse()?;
        let file = format!("{name}-{hash}");
        let mut pack = File::open(dir.join(format!("{file}.pack"))).await?;
        let bytes = pack.metadata().await?.len();
        let mut verify = git(dir)
            .args(["verify-pack", "-v", &format!("{file}.idx")])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(verify.stdout.take().unwrap()).lines();
        let mut positions = HashMap::new();
        let mut ids = Vec::new();
        let mut offset = 12u64;
        while let Some(line) = lines.next_line().await? {
            let mut fields = line.split_ascii_whitespace();
            let Ok(id) = fields.next().unwrap_or_default().parse::<Oid>() else {
                continue;
            };
            let size: u64 = fields.nth(2).context("missing size")?.parse()?;
            ensure!(
                fields.next().context("missing offset")?.parse::<u64>()? == offset,
                "non-contiguous pack"
            );
            offset += size;
            let base = if fields.next().is_some() {
                let oid: Oid = fields.next().context("missing base")?.parse()?;
                *positions.get(&oid).context("delta before its base")?
            } else {
                0u32
            };
            ids.extend_from_slice(&id.0);
            ids.extend_from_slice(&offset.to_be_bytes());
            ids.extend_from_slice(&base.to_be_bytes());
            positions.insert(id, (ids.len() / RECORD) as u32);
        }
        finish(verify, "verify-pack").await?;
        ensure!(
            offset + 20 == bytes && positions.len() == plan.objects.len() && plan.objects.iter().all(|id| positions.contains_key(id)),
            "clone pack differs from plan"
        );
        let mut idx = File::open(dir.join(format!("{file}.idx"))).await?;
        let idx_bytes = idx.metadata().await?.len();
        let download = Download {
            hash,
            sha256: digest(&mut pack).await?,
            idx_bytes,
            idx_sha256: digest(&mut idx).await?,
        };
        Ok((pack, idx, download, ids))
    }
}

fn index(dir: &Path) -> anyhow::Result<Child> {
    Ok(git(dir)
        .args(["index-pack", "--stdin", "--threads=1"])
        .stdin(Stdio::piped())
        .spawn()?)
}

async fn digest(file: &mut File) -> anyhow::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 256 << 10];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    file.rewind().await?;
    Ok(hex::encode(hash.finalize()))
}

// Git's name hash emphasizes the last few bytes. Mix in the directory
// so e.g. many versions of different index.ts files don't share a window.
fn path_hint(parent: u64, name: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    parent.hash(&mut hash);
    name.hash(&mut hash);
    hash.finish()
}

async fn list_objects(dir: &Path, tips: &[Oid], plan: &ClonePlan, shallow: bool) -> anyhow::Result<()> {
    // rev-list supplies Git's path hints. Put commits and trees first so
    // blob:none is a short range read. Never interpret a path as a filename.
    let mut revs = git(dir);
    revs.args(["rev-list", "--objects", "--stdin"]);
    if shallow {
        revs.arg("--no-walk");
    }
    let mut revs = revs.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut stdin = revs.stdin.take().unwrap();
    let mut lines = BufReader::new(revs.stdout.take().unwrap());
    let meta = plan.objects[..plan.blob_start].iter().copied().collect::<HashSet<_>>();
    let mut all = BufWriter::new(File::create(dir.join("all")).await?);
    let mut blobs = BufWriter::new(File::create(dir.join("blobs")).await?);
    let send = async move {
        for id in tips {
            stdin.write_all(format!("{id}\n").as_bytes()).await?;
        }
        drop(stdin);
        anyhow::Ok(())
    };
    let split = async {
        let mut line = Vec::new();
        while lines.read_until(b'\n', &mut line).await? > 0 {
            let id = Oid(code_git::ObjectId::from_hex(line.get(..40).unwrap_or_default())
                .context("invalid rev-list id")?
                .0);
            if meta.contains(&id) {
                all.write_all(&line).await?;
            } else {
                let path = line.strip_suffix(b"\n").unwrap_or(&line).get(41..).unwrap_or_default();
                let hint = path.split(|b| *b == b'/').fold(0, path_hint);
                blobs.write_all(format!("{id} {hint:016x}\n").as_bytes()).await?;
            }
            line.clear();
        }
        anyhow::Ok(())
    };
    tokio::try_join!(send, split)?;
    finish(revs, "rev-list").await?;
    blobs.flush().await?;
    tokio::io::copy(&mut File::open(dir.join("blobs")).await?, &mut all).await?;
    all.flush().await?;
    Ok(())
}

async fn private_repo() -> anyhow::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = builder.tempdir()?;
    let dir = temp.path();
    finish(
        git(dir).args(["init", "--bare", "--template=", "--object-format=sha1"]).spawn()?,
        "init",
    )
    .await?;
    Ok(temp)
}

fn pack_objects(dir: &Path) -> Command {
    let mut cmd = git(dir);
    cmd.args([
        "pack-objects",
        "--quiet",
        "--threads=1",
        "--window-memory=32m",
        "--depth=50",
        "--no-reuse-object",
        "--no-delta-base-offset",
        "--window=10",
    ]);
    cmd
}

impl Code {
    /// The plan can be missing arbitrary trees, parents and delta bases. Only
    /// give Git these objects, never walk history or let it add other objects.
    pub(crate) async fn compact_entries(
        &self,
        repo: &str,
        objects: &[code_git::ObjectId],
        lease: &std::sync::Arc<code_git::Lease>,
    ) -> anyhow::Result<Option<tokio::io::Take<File>>> {
        use code_git::budget::Charge;
        if objects.len() > super::MAX_IDS {
            return Ok(None);
        }
        // Git takes up to two seconds for it: only if nobody else needs the processor.
        let mut work = lease.work();
        if !work.on_now() {
            return Ok(None);
        }
        work.rest();
        // Same working set as the owner builder. Never wait for another
        // transfer to make room for this optional optimization.
        let Some(_held) = Charge::spare(lease, (512 << 20) + objects.len() as u64 * 192, 0) else {
            return Ok(None);
        };
        let temp = private_repo().await?;
        let dir = temp.path();
        let ids = objects.iter().map(|o| Oid(o.0)).collect::<Vec<_>>();
        let mut hints = ids.iter().map(|id| (*id, 0u64)).collect::<HashMap<_, _>>();
        self.seed(dir, repo, &ids, Some(&mut hints)).await?;
        let mut list = BufWriter::new(File::create(dir.join("list")).await?);
        for id in ids {
            list.write_all(format!("{id} {:016x}\n", hints[&id]).as_bytes()).await?;
        }
        list.flush().await?;
        let output = tempfile::tempfile_in(dir)?;
        // (Everything Git reads from here on is on this disk.)
        if !work.on_now() {
            return Ok(None);
        }
        let child = pack_objects(dir)
            .arg("--stdout")
            .stdin(std::fs::File::open(dir.join("list"))?)
            .stdout(output.try_clone()?)
            .spawn()?;
        finish(child, "pack-objects").await?;
        drop(work);
        let mut file = File::from_std(output);
        let len = file.metadata().await?.len();
        file.rewind().await?;
        let mut header = [0; 12];
        file.read_exact(&mut header).await?;
        ensure!(
            len >= 32 && &header[..4] == b"PACK" && header[8..] == (objects.len() as u32).to_be_bytes(),
            "invalid live pack"
        );
        Ok(Some(file.take(len - 32)))
    }

    async fn seed(&self, dir: &Path, repo: &str, ids: &[Oid], mut hints: Option<&mut HashMap<Oid, u64>>) -> anyhow::Result<()> {
        let mut child = index(dir)?;
        let mut input = BufWriter::with_capacity(256 << 10, child.stdin.take().unwrap());
        let (mut writer, header) = Writer::uncompressed(ids.len() as u32);
        input.write_all(&header).await?;
        let mut batches = std::pin::pin!(self.store.git_batches(repo, ids));
        let mut bytes = 0u64;
        let mut order = ids.iter();
        while let Some(batch) = batches.next().await {
            for (kind, data) in batch? {
                let id = order.next().context("unexpected pack object")?;
                if let Some(names) = hints.as_deref_mut() {
                    bytes += data.len() as u64;
                    ensure!(bytes <= 8 << 30, "live pack scratch limit");
                    // Hash only names in the plan. Raw tree paths never enter
                    // line-oriented pack-objects input, even for hostile trees.
                    if kind == code_store::Kind::Tree && data.len() <= 1 << 20 {
                        // Clone plans visit directories before their children.
                        // A partial plan may lack the parent, so zero is fine.
                        let parent = names[id];
                        for entry in code_store::git::parse_tree(&data)? {
                            if let Some(name) = names.get_mut(&entry.oid) {
                                *name = path_hint(parent, &entry.name);
                            }
                        }
                    }
                }
                input.write_all(&writer.entry(kind_to_git(kind), &data)).await?;
            }
        }
        input.write_all(&writer.finish()).await?;
        input.flush().await?;
        drop(input);
        finish(child, "index-pack").await
    }
}
