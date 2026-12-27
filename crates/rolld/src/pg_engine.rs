//! The `roll-engine` this node runs Postgres' computes on (`ROLL_PG_ENGINE`): a path, or
//! `s3://<bucket>[/<prefix>]`, where `.github/workflows/pg-engine-release.yml` puts each build.
//!
//! rolld names one build by its SHA-256 (`pg-engine.json`), so what runs changes only with a
//! commit here, and an engine is built only when it changes itself, not with every rolld.

use crate::supervise::sha256_file;
use anyhow::{Context, ensure};
use pg_storage::{Objects, StorageConfig};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PINNED: &str = include_str!("pg-engine.json");

/// The build for this machine's processor.
fn pinned() -> anyhow::Result<String> {
    let all: serde_json::Value = serde_json::from_str(PINNED).context("pg-engine.json")?;
    let hash = all[std::env::consts::ARCH].as_str().unwrap_or_default();
    ensure!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "pg-engine.json names no roll-engine for {}: set ROLL_PG_ENGINE to a built one's path", std::env::consts::ARCH);
    Ok(hash.to_string())
}

/// The engine `spec` names, on this machine: fetched into `home` and checked when it's in a bucket.
pub async fn locate(spec: &str, home: &Path) -> anyhow::Result<PathBuf> {
    let Some(at) = spec.strip_prefix("s3://") else { return Ok(PathBuf::from(spec)) };
    let (bucket, prefix) = at.split_once('/').unwrap_or((at, ""));
    let prefix = prefix.trim_matches('/');
    let config = StorageConfig::S3 {
        bucket: bucket.to_string(),
        region: std::env::var("AWS_REGION").ok().filter(|r| !r.is_empty()),
        endpoint: std::env::var("ROLL_S3_ENDPOINT").ok().filter(|e| !e.is_empty()),
        prefix: (!prefix.is_empty()).then(|| prefix.to_string()),
    };
    fetch(&Objects::new(&config)?, &pinned()?, home).await
}

async fn fetch(objects: &Objects, want: &str, home: &Path) -> anyhow::Result<PathBuf> {
    let file = home.join(format!("roll-engine-{want}"));
    if file.exists() && sha256_file(&file).await? == want {
        return Ok(file);
    }
    let (key, begun) = (format!("releases/pg-engine/{want}"), Instant::now());
    let tmp = file.with_extension("tmp");
    let out = tokio::fs::File::create(&tmp).await.with_context(|| tmp.display().to_string())?;
    let bytes = tokio::time::timeout(Duration::from_secs(120), objects.download(&key, out)).await.with_context(|| format!("fetching {key} timed out"))?.with_context(|| format!("fetching {key}"))?;
    let got = sha256_file(&tmp).await?;
    ensure!(got == want, "{key} is {got}");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, &file)?;
    tracing::info!(bytes, ms = begun.elapsed().as_millis() as u64, engine = want, "postgres: fetched the engine");
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_engine_is_fetched_once_and_only_as_named() {
        let dir = tempfile::tempdir().unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().join("bucket"))).unwrap();
        let named = dir.path().join("named");
        std::fs::write(&named, b"engine").unwrap();
        let want = sha256_file(&named).await.unwrap();
        let key = format!("releases/pg-engine/{want}");
        objects.put(&key, b"another".to_vec().into()).await.unwrap();
        assert!(fetch(&objects, &want, dir.path()).await.unwrap_err().to_string().contains(&key));
        objects.put(&key, b"engine".to_vec().into()).await.unwrap();
        let at = fetch(&objects, &want, dir.path()).await.unwrap();
        assert_eq!(std::fs::read(&at).unwrap(), b"engine");
        assert_eq!(std::fs::metadata(&at).unwrap().permissions().mode() & 0o777, 0o755);
        objects.delete(&key).await.unwrap();
        assert_eq!(fetch(&objects, &want, dir.path()).await.unwrap(), at);
    }
}
