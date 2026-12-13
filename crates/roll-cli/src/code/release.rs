//! `roll code release …`: a repo's releases and their files over the HTTP API
//! (docs/code/http-api.md, "Releases"), as GitHub's `gh release` does. A file past 64 MiB goes up
//! in parts (api.roll.sh sits behind Cloudflare's 100 MB request limit); a download checks the
//! file's SHA-256 against the release's `digest`.

use super::{Client, Spec, enc, pretty, when};
use crate::s;
use anyhow::{Context, bail};
use clap::Subcommand;
use reqwest::Method;
use roll_crypto::sha2::{Digest, Sha256};
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// A file up to this goes up as one request; past it, in parts of this (the server's `MAX_PART`).
const PART: u64 = 64 << 20;

/// [`PART`], or less when `ROLL_CODE_PART_BYTES` says so (tests send parts of a few bytes).
fn part() -> u64 {
    std::env::var("ROLL_CODE_PART_BYTES").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0 && *n <= PART).unwrap_or(PART)
}

#[derive(Subcommand)]
pub enum ReleaseCmd {
    /// A repo's releases, newest first (drafts too, for its writers).
    List {
        /// owner/repo
        repo: String,
    },
    /// One release (by tag, or `latest`) and its files.
    View { repo: String, tag: String },
    /// Make a release of a tag, with files. A tag that doesn't exist is made at `--target` (the
    /// default branch) when the release is published.
    Create {
        repo: String,
        tag: String,
        /// The title (the tag when none).
        #[arg(long, short)]
        title: Option<String>,
        /// The notes, in markdown.
        #[arg(long, short)]
        notes: Option<String>,
        /// The notes from a file (`-` for stdin).
        #[arg(long, short = 'F', conflicts_with = "notes")]
        notes_file: Option<PathBuf>,
        /// Where a new tag is made: a branch, tag or changeset.
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        draft: bool,
        #[arg(long)]
        prerelease: bool,
        /// Files to upload to it.
        files: Vec<PathBuf>,
    },
    /// Upload files to a release (by tag).
    Upload {
        repo: String,
        tag: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Download a release's files (all, or those `--pattern` matches; `*` is any run of
    /// characters), each checked against its SHA-256.
    Download {
        repo: String,
        /// The release's tag (the latest when none).
        tag: Option<String>,
        #[arg(long, short)]
        pattern: Option<String>,
        /// Where to save them.
        #[arg(long, short = 'D', default_value = ".")]
        dir: PathBuf,
        /// Replace a file that's already there.
        #[arg(long)]
        clobber: bool,
    },
    /// Delete a release (its tag stays) and its files.
    Delete {
        repo: String,
        tag: String,
        /// Don't ask for confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Delete one file of a release.
    DeleteFile { repo: String, tag: String, name: String },
}

pub(super) async fn release(c: &Client<'_>, json_out: bool, cmd: ReleaseCmd) -> anyhow::Result<()> {
    match cmd {
        ReleaseCmd::List { repo } => {
            let spec = Spec::parse(&repo)?;
            let list = c.get(&format!("{}/releases", spec.path())).await?;
            if json_out {
                return pretty(&list);
            }
            for r in list.as_array().into_iter().flatten() {
                println!("{:<20} {:<30} {:<10} {:>3} files  {}", s(&r["tag"]), s(&r["name"]), state(r), r["assets"].as_array().map_or(0, Vec::len), when(&r["published_at"]));
            }
            Ok(())
        }
        ReleaseCmd::View { repo, tag } => {
            let r = by_tag(c, &Spec::parse(&repo)?, &tag).await?;
            if json_out {
                return pretty(&r);
            }
            println!("{} ({}) {}", s(&r["name"]), s(&r["tag"]), state(&r));
            if !s(&r["body"]).is_empty() {
                println!("\n{}\n", s(&r["body"]));
            }
            for a in r["assets"].as_array().into_iter().flatten() {
                println!("  {:<40} {:>12}  {:>6} downloads  {}", s(&a["name"]), a["size"].as_u64().unwrap_or(0), a["downloads"].as_u64().unwrap_or(0), s(&a["digest"]));
            }
            Ok(())
        }
        ReleaseCmd::Create { repo, tag, title, notes, notes_file, target, draft, prerelease, files } => {
            let spec = Spec::parse(&repo)?;
            for f in &files {
                std::fs::metadata(f).with_context(|| format!("{}", f.display()))?;
            }
            let body = match (notes, notes_file) {
                (Some(n), _) => n,
                (None, Some(p)) if p.as_os_str() == "-" => super::read_stdin()?,
                (None, Some(p)) => std::fs::read_to_string(&p).with_context(|| format!("{}", p.display()))?,
                (None, None) => String::new(),
            };
            let mut req = json!({ "tag": tag, "body": body, "draft": draft, "prerelease": prerelease });
            if let Some(t) = title {
                req["name"] = json!(t);
            }
            if let Some(t) = target {
                req["target"] = json!(t);
            }
            let r = c.post(&format!("{}/releases", spec.path()), req).await?;
            let uploaded = upload_all(c, &spec, &s(&r["id"]), &files).await?;
            if json_out {
                let mut r = r;
                r["assets"] = Value::Array(uploaded);
                return pretty(&r);
            }
            println!("{} {} ({} files)", if draft { "drafted" } else { "released" }, s(&r["tag"]), files.len());
            Ok(())
        }
        ReleaseCmd::Upload { repo, tag, files } => {
            let spec = Spec::parse(&repo)?;
            let r = by_tag(c, &spec, &tag).await?;
            let uploaded = upload_all(c, &spec, &s(&r["id"]), &files).await?;
            if json_out {
                return pretty(&Value::Array(uploaded));
            }
            for a in &uploaded {
                println!("{}  {}", s(&a["name"]), s(&a["digest"]));
            }
            Ok(())
        }
        ReleaseCmd::Download { repo, tag, pattern, dir, clobber } => {
            let spec = Spec::parse(&repo)?;
            let r = by_tag(c, &spec, tag.as_deref().unwrap_or("latest")).await?;
            let assets: Vec<&Value> = r["assets"].as_array().into_iter().flatten().filter(|a| pattern.as_deref().is_none_or(|p| matches(p, &s(&a["name"])))).collect();
            if assets.is_empty() {
                bail!("{} has no file{}", s(&r["tag"]), pattern.map(|p| format!(" matching {p:?}")).unwrap_or_default());
            }
            std::fs::create_dir_all(&dir).with_context(|| format!("{}", dir.display()))?;
            let mut saved = Vec::new();
            for a in assets {
                let path = download(c, &spec, &r, a, &dir, clobber).await?;
                if !json_out {
                    println!("{}", path.display());
                }
                saved.push(json!({ "name": a["name"], "path": path.display().to_string(), "digest": a["digest"] }));
            }
            if json_out {
                return pretty(&Value::Array(saved));
            }
            Ok(())
        }
        ReleaseCmd::Delete { repo, tag, yes } => {
            let spec = Spec::parse(&repo)?;
            let r = by_tag(c, &spec, &tag).await?;
            if !yes {
                let stdin = std::io::stdin();
                if !stdin.is_terminal() {
                    bail!("pass --yes to delete the release {tag} without a prompt");
                }
                eprint!("Delete the release {tag} and its files (the tag stays)? Type the tag to confirm: ");
                std::io::stderr().flush()?;
                let mut line = String::new();
                stdin.lock().read_line(&mut line)?;
                if line.trim() != tag {
                    bail!("not deleted");
                }
            }
            c.call(Method::DELETE, &format!("{}/releases/{}", spec.path(), enc(&s(&r["id"]))), None).await?;
            if !json_out {
                println!("deleted the release {tag}");
            }
            Ok(())
        }
        ReleaseCmd::DeleteFile { repo, tag, name } => {
            let spec = Spec::parse(&repo)?;
            let r = by_tag(c, &spec, &tag).await?;
            let a = r["assets"].as_array().into_iter().flatten().find(|a| a["name"] == json!(name)).with_context(|| format!("{tag} has no file named {name}"))?;
            c.call(Method::DELETE, &format!("{}/releases/{}/assets/{}", spec.path(), enc(&s(&r["id"])), enc(&s(&a["id"]))), None).await?;
            if !json_out {
                println!("deleted {name}");
            }
            Ok(())
        }
    }
}

fn state(r: &Value) -> &'static str {
    if r["draft"] == json!(true) {
        "draft"
    } else if r["prerelease"] == json!(true) {
        "prerelease"
    } else if r["latest"] == json!(true) {
        "latest"
    } else {
        ""
    }
}

/// A release by its tag (each part of it encoded: a tag may hold `/`), or the latest.
async fn by_tag(c: &Client<'_>, spec: &Spec, tag: &str) -> anyhow::Result<Value> {
    if tag == "latest" {
        return c.get(&format!("{}/releases/latest", spec.path())).await;
    }
    let path: Vec<String> = tag.split('/').map(enc).collect();
    c.get(&format!("{}/releases/tags/{}", spec.path(), path.join("/"))).await
}

/// `name` against `pattern`, where `*` is any run of characters.
fn matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if parts.len() == 1 {
        return pattern == name;
    }
    if !name.starts_with(first) || !name[first.len()..].ends_with(last) || name.len() < first.len() + last.len() {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

async fn upload_all(c: &Client<'_>, spec: &Spec, release: &str, files: &[PathBuf]) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    for f in files {
        out.push(upload(c, spec, release, f).await.with_context(|| format!("uploading {}", f.display()))?);
    }
    Ok(out)
}

/// The answer's JSON, or its error.
async fn answer(res: reqwest::Response) -> anyhow::Result<Value> {
    let status = res.status();
    let text = res.text().await?;
    let v = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) };
    if !status.is_success() {
        bail!("{}", super::err(status, &v));
    }
    Ok(v)
}

/// One file: its bytes as one request's body (streamed), or in parts past [`part`], each sent again
/// twice if roll couldn't be reached. A file that failed in parts is deleted.
async fn upload(c: &Client<'_>, spec: &Spec, release: &str, file: &Path) -> anyhow::Result<Value> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let name = file.file_name().and_then(|n| n.to_str()).with_context(|| format!("{} has no file name", file.display()))?;
    let size = std::fs::metadata(file)?.len();
    let assets = format!("{}/releases/{}/assets", spec.path(), enc(release));
    let part = part();
    if size <= part {
        let f = tokio::fs::File::open(file).await?;
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(f));
        let res = c
            .request(Method::POST, &format!("{assets}?name={}", enc(name)))
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(body)
            .send()
            .await?;
        return answer(res).await;
    }
    let begun = c.post(&format!("{assets}/uploads?name={}&size={size}&part_size={part}", enc(name)), json!({})).await?;
    let id = s(&begun["id"]);
    let parts = begun["parts"].as_u64().unwrap_or(0);
    let sent: anyhow::Result<Value> = async {
        let mut f = tokio::fs::File::open(file).await?;
        for n in 0..parts {
            let len = part.min(size - n * part);
            let mut buf = vec![0u8; len as usize];
            f.seek(std::io::SeekFrom::Start(n * part)).await?;
            f.read_exact(&mut buf).await?;
            let buf = bytes::Bytes::from(buf);
            let path = format!("{assets}/{}/parts/{n}", enc(&id));
            let mut attempt = 0;
            loop {
                match c.request(Method::PUT, &path).body(buf.clone()).send().await {
                    Ok(res) => {
                        answer(res).await?;
                        break;
                    }
                    Err(e) if attempt < 2 && (e.is_connect() || e.is_timeout() || e.is_request()) => attempt += 1,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        c.post(&format!("{assets}/{}/complete", enc(&id)), json!({})).await
    }
    .await;
    if sent.is_err() {
        let _ = c.send(Method::DELETE, &format!("{assets}/{}", enc(&id)), None).await;
    }
    sent
}

/// Save one file in `dir`, under a name it gets only once its SHA-256 matched the release's.
async fn download(c: &Client<'_>, spec: &Spec, r: &Value, a: &Value, dir: &Path, clobber: bool) -> anyhow::Result<PathBuf> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let name = s(&a["name"]);
    // The server refuses such names; a file is still only ever saved in `dir`.
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        bail!("{name:?} isn't a file name to save");
    }
    let path = dir.join(&name);
    if path.exists() && !clobber {
        bail!("{} is already there (--clobber replaces it)", path.display());
    }
    let tags: Vec<String> = s(&r["tag"]).split('/').map(enc).collect();
    let res = c.request(Method::GET, &format!("{}/releases/download/{}/{}", spec.path(), tags.join("/"), enc(&name))).send().await?;
    if !res.status().is_success() {
        answer(res).await?;
        bail!("{name}: no answer");
    }
    let partial = dir.join(format!(".{name}.roll-download"));
    let mut out = tokio::fs::File::create(&partial).await.with_context(|| format!("{}", partial.display()))?;
    let mut hash = Sha256::new();
    let mut stream = res.bytes_stream();
    let written: anyhow::Result<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            hash.update(&chunk);
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(())
    }
    .await;
    let got = format!("sha256:{}", hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>());
    let wrong = match (&written, a["digest"].as_str()) {
        (Err(_), _) => true,
        (Ok(()), Some(want)) => want != got,
        (Ok(()), None) => false,
    };
    if wrong {
        let _ = tokio::fs::remove_file(&partial).await;
        written?;
        bail!("{name}: its bytes don't match its SHA-256 ({got}, the release says {})", s(&a["digest"]));
    }
    tokio::fs::rename(&partial, &path).await?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn patterns_match_any_run_with_a_star() {
        assert!(matches("*.zip", "tool-linux.zip") && matches("tool-*-x64.tar.gz", "tool-linux-x64.tar.gz") && matches("*", "a"));
        assert!(matches("exact.bin", "exact.bin") && !matches("exact.bin", "exact.bin2"));
        assert!(!matches("*.zip", "tool.tar") && !matches("a*b*c", "acb") && !matches("ab*ba", "aba"));
    }
}
