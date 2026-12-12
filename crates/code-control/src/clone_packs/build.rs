//! Git runs against a private object database, never a checkout. Only object ids
//! go into commands. No inherited repository, templates, config, hooks or refs.

use super::{Generation, Pack, RECORD, prefix};
use crate::{Code, git::kind_to_git};
use anyhow::{Context, ensure};
use code_git::pack::Writer;
use code_store::{ClonePlan, Oid};
use futures::StreamExt;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Stdio,
};
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter},
    process::{Child, Command},
};

fn git(dir: &Path) -> Command {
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
        .args(["-c", "core.deltaBaseCacheLimit=32m", "-c", "pack.deltaCacheSize=32m", "-c", "pack.threads=2"]);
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
    ) -> anyhow::Result<(Pack, Pack)> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let temp = builder.tempdir()?;
        let dir = temp.path();
        finish(git(dir).args(["init", "--bare", "--template=", "--object-format=sha1"]).spawn()?, "init").await?;
        let lease = self.git_budget.lease();
        // Two-thread verify-pack peaked at 485 MiB on roll's 158k objects.
        // Reserve that working set plus the plan, index and lookup tables.
        lease.charge((512 << 20) + plan.objects.len() as u64 * 192).await?;
        let mut missing = plan.objects.iter().copied().collect::<HashSet<_>>();
        if let Some(g) = old {
            // Re-seed from the last pack in one GET instead of reading every blob
            // again. index-pack verifies its checksum before we rely on its ids.
            let key = format!("{}/{}/full", prefix(repo), g.id);
            if let Some(ids) = self.objects.get(&format!("{key}.ids")).await?
                && ids.len() == g.full.count * RECORD
                && let Some((mut stream, len)) = self.objects.get_stream(&format!("{key}.pack"), None).await?
                && len == g.full.bytes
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
            let mut child = index(dir)?;
            let mut input = BufWriter::with_capacity(256 << 10, child.stdin.take().unwrap());
            let (mut writer, header) = Writer::uncompressed(missing.len() as u32);
            input.write_all(&header).await?;
            let mut batches = std::pin::pin!(self.store.git_batches(repo, &missing));
            while let Some(batch) = batches.next().await {
                for (kind, data) in batch? {
                    input.write_all(&writer.entry(kind_to_git(kind), &data)).await?;
                }
            }
            input.write_all(&writer.finish()).await?;
            input.flush().await?;
            drop(input);
            finish(child, "index-pack").await?;
        }

        // rev-list supplies Git's path hints. Put commits and trees first so
        // blob:none is a short range read. Never interpret a path as a filename.
        let mut revs =
            git(dir).args(["rev-list", "--objects", "--stdin"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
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
                let id = Oid(code_git::ObjectId::from_hex(line.get(..40).unwrap_or_default()).context("invalid rev-list id")?.0);
                if meta.contains(&id) {
                    all.write_all(&line).await?;
                } else {
                    blobs.write_all(&line).await?;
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
        let mut tip = BufWriter::new(File::create(dir.join("tip")).await?);
        for id in &snapshot.objects {
            tip.write_all(format!("{id}\n").as_bytes()).await?;
        }
        tip.flush().await?;
        let full = self.pack(dir, path, "full", "all", plan).await?;
        let snapshot = self.pack(dir, path, "snapshot", "tip", snapshot).await?;
        Ok((full, snapshot))
    }

    async fn pack(&self, dir: &Path, path: &str, name: &str, list: &str, plan: &ClonePlan) -> anyhow::Result<Pack> {
        // REF_DELTA survives omission of unrelated entries. A tip pack has no
        // dependencies at all: any subset works even after files change or vanish.
        let result = git(dir)
            .args([
                "pack-objects",
                "--quiet",
                "--threads=2",
                "--window-memory=32m",
                "--depth=50",
                "--no-reuse-object",
                "--no-delta-base-offset",
                if name == "full" { "--window=10" } else { "--window=0" },
                name,
            ])
            .stdin(std::fs::File::open(dir.join(list))?)
            .stdout(Stdio::piped())
            .output()
            .await?;
        ensure!(result.status.success(), "git pack-objects failed");
        let hash: Oid = std::str::from_utf8(&result.stdout)?.trim().parse()?;
        let file = format!("{name}-{hash}");
        let mut pack = File::open(dir.join(format!("{file}.pack"))).await?;
        let bytes = pack.metadata().await?.len();
        let mut verify = git(dir).args(["verify-pack", "-v", &format!("{file}.idx")]).stdout(Stdio::piped()).spawn()?;
        let mut lines = BufReader::new(verify.stdout.take().unwrap()).lines();
        let mut positions = HashMap::new();
        let mut ids = Vec::new();
        let mut offset = 12u64;
        while let Some(line) = lines.next_line().await? {
            let mut fields = line.split_ascii_whitespace();
            let Ok(id) = fields.next().unwrap_or_default().parse::<Oid>() else { continue };
            let size: u64 = fields.nth(2).context("missing size")?.parse()?;
            ensure!(fields.next().context("missing offset")?.parse::<u64>()? == offset, "non-contiguous pack");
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
            offset + 20 == bytes
                && positions.len() == plan.objects.len()
                && plan.objects.iter().all(|id| positions.contains_key(id)),
            "clone pack differs from plan"
        );
        let key = format!("{path}/{name}");
        ensure!(self.objects.upload(&format!("{key}.pack"), &mut pack).await? == bytes, "short upload");
        self.objects.put(&format!("{key}.ids"), ids.into()).await?;
        Ok(Pack { bytes, count: positions.len() })
    }
}

fn index(dir: &Path) -> anyhow::Result<Child> {
    Ok(git(dir).args(["index-pack", "--stdin", "--threads=2"]).stdin(Stdio::piped()).spawn()?)
}
