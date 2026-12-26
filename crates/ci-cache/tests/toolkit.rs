//! The real `@actions/cache`, in a temporary directory, against the service. Skipped without Node.

mod common;

use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

const TOOLKIT: &str = "@actions/cache@6.3.0";

/// Saves a small archive and one past the toolkit's 128 MiB single upload (random bytes, so zstd
/// leaves it that big), restores both, saves one again, and downloads with the Azure SDK as the
/// toolkit does from an Azure host.
const SCRIPT: &str = r#"
import * as cache from '@actions/cache'
import { BlockBlobClient } from '@azure/storage-blob'
import { randomBytes, createHash } from 'node:crypto'
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import assert from 'node:assert/strict'

const hash = f => createHash('sha256').update(readFileSync(f)).digest('hex')
for (const [name, size] of [['small', 100_000], ['large', 140 * 1024 * 1024]]) {
  mkdirSync(name)
  writeFileSync(`${name}/data`, randomBytes(size))
  const before = hash(`${name}/data`)
  assert.equal(await cache.restoreCache([name], `${name}-1`, [`${name}-`]), undefined)
  assert.ok((await cache.saveCache([name], `${name}-1`)) > 0)
  rmSync(name, { recursive: true })
  assert.equal(await cache.restoreCache([name], `${name}-2`, [`${name}-`]), `${name}-1`)
  assert.equal(hash(`${name}/data`), before)
}
assert.equal(await cache.saveCache(['small'], 'small-1'), -1)

const url = process.env.ACTIONS_RESULTS_URL
const post = (method, body) => fetch(`${url}/twirp/github.actions.results.api.v1.CacheService/${method}`, {
  method: 'POST',
  headers: { authorization: `Bearer ${process.env.ACTIONS_RUNTIME_TOKEN}`, 'content-type': 'application/json' },
  body: JSON.stringify(body)
}).then(r => r.json())
const data = randomBytes(9 * 1024 * 1024)
const { signed_upload_url } = await post('CreateCacheEntry', { key: 'sdk', version: 'v' })
await new BlockBlobClient(signed_upload_url).uploadData(data, { blockSize: 1024 * 1024, maxSingleShotSize: 1024, concurrency: 8 })
assert.equal((await post('FinalizeCacheEntryUpload', { key: 'sdk', version: 'v', size_bytes: `${data.length}` })).ok, true)
const { signed_download_url } = await post('GetCacheEntryDownloadURL', { key: 'sdk', version: 'v' })
const blob = new BlockBlobClient(signed_download_url)
assert.equal((await blob.getProperties()).contentLength, data.length)
assert.ok(data.equals(await blob.downloadToBuffer(0, data.length, { concurrency: 8 })))
console.log('toolkit ok')
"#;

#[tokio::test(flavor = "multi_thread")]
async fn the_real_toolkit_saves_and_restores() {
    if !Command::new("node").arg("--version").stdout(Stdio::null()).status().await.is_ok_and(|s| s.success()) {
        eprintln!("skipped: no Node");
        return;
    }
    let c = common::start().await;
    let temp = tempfile::tempdir().unwrap();
    // The toolkit tars paths relative to the workspace: on macOS, not through a symbolic link.
    let dir = temp.path().canonicalize().unwrap();
    std::fs::write(dir.join("package.json"), r#"{"private":true,"type":"module"}"#).unwrap();
    std::fs::write(dir.join("test.mjs"), SCRIPT).unwrap();
    run(&dir, "npm", &["install", "--ignore-scripts", "--no-audit", "--no-fund", TOOLKIT], c.at("main")).await;
    let out = run(&dir, "node", &["test.mjs"], c.at("main")).await;
    assert!(out.contains("toolkit ok"), "{out}");
    assert!(out.contains("Failed to save: Unable to reserve cache with key small-1, another job may be creating this cache."), "said, not warned: {out}");
    assert!(!out.contains("::warning::") && !out.contains("::error::"), "{out}");
    // The large one went up in 64 MiB blocks.
    assert_eq!(c.blobs.keys().iter().filter(|k| k.contains("/list-")).count(), 2);
}

async fn run(dir: &Path, program: &str, args: &[&str], url: &str) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .envs([("ACTIONS_CACHE_SERVICE_V2", "True"), ("ACTIONS_RESULTS_URL", url), ("ACTIONS_RUNTIME_TOKEN", "github's")])
        .env("RUNNER_TEMP", dir)
        .env("GITHUB_WORKSPACE", dir)
        .env_remove("GITHUB_SERVER_URL")
        .env_remove("ACTIONS_CACHE_MODE")
        .output()
        .await
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{program} {args:?}: {text}");
    text
}
