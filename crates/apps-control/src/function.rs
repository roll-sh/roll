//! A function from the dashboard (docs/apps/README.md, "Functions from the dashboard"; Railway
//! Functions, Cloud Run's inline editor): an upload service (`Source::Upload { function: true }`)
//! whose tree is a few text files, `index.ts` (or `index.js`) at its root, built by the
//! `functions` builder as a service of its own. The dashboard's editor and `roll apps function`
//! deploy it the way `roll up` deploys any tree (a bundle to `…/deploys`); every such upload is
//! held to [`MAX_FILES`] files of [`MAX_FILE_BYTES`] here, and `GET …/function` reads the newest
//! one back for the editor.

use crate::model::{Build, Builder, Source};
use crate::{Apps, Error, Result};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// The most files a function holds.
pub const MAX_FILES: usize = 20;
/// The most bytes of one of its files.
pub const MAX_FILE_BYTES: u64 = 256 << 10;
/// The most bytes of its bundle: its files at their largest, and a tar's headers beside them
/// (checked before one is read: an older folder upload can be far larger).
const MAX_BUNDLE_BYTES: u64 = MAX_FILES as u64 * MAX_FILE_BYTES + (1 << 20);
/// A function's deploy that names an image: refused, as an uploaded image is.
pub(crate) const NOT_AN_IMAGE: &str = "a function deploys its files, not an image";
/// What unpacking one may write: its files, and the directories they're in.
const LIMITS: roll_fetch::Limits = roll_fetch::Limits { max_bytes: MAX_FILES as u64 * MAX_FILE_BYTES, max_file_bytes: MAX_FILE_BYTES, max_entries: 2 * MAX_FILES as u64 };

/// A function is built by the `functions` builder: any other would build its tree as an app.
pub(crate) fn check_settings(source: &Source, build: &Build) -> Result<()> {
    if matches!(source, Source::Upload { function: true }) && build.builder != Builder::Functions {
        return Err(Error::BadRequest("a function is built by the functions builder: set build.builder to \"functions\"".into()));
    }
    Ok(())
}

/// A function's files from an uploaded bundle: `(path, text)`, sorted, or why it isn't one (more
/// than [`MAX_FILES`] files, one over [`MAX_FILE_BYTES`], a link, a file that isn't UTF-8 text or
/// is named as a secret's, no `index.ts` or `index.js` at its root).
pub(crate) fn files(bundle: &[u8]) -> Result<Vec<(String, String)>> {
    let bad = |why: String| Error::BadRequest(format!("a function is at most {MAX_FILES} text files of {} KiB each, with index.ts or index.js at its root: {why}", MAX_FILE_BYTES >> 10));
    if bundle.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(bad(format!("its bundle is over {} MiB", MAX_BUNDLE_BYTES >> 20)));
    }
    let dir = tempfile::Builder::new().prefix("roll-apps-function-").tempdir().map_err(|e| Error::Internal(e.to_string()))?;
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).map_err(|e| Error::Internal(e.to_string()))?;
    roll_fetch::unpack(std::io::Cursor::new(bundle), &tree, &dir.path().join("env"), LIMITS).map_err(|e| bad(format!("{e:#}")))?;
    let mut out = Vec::new();
    walk(&tree, "", &mut out).map_err(bad)?;
    if out.len() > MAX_FILES {
        return Err(bad(format!("it has {} files", out.len())));
    }
    if apps_build::functions::entry(&apps_build::DirTree::new(&tree)).is_none() {
        return Err(bad("there's no index.ts or index.js at its root (or it has netlify/functions/ or api/, a site's functions)".into()));
    }
    out.sort();
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) -> std::result::Result<(), String> {
    let mut names: Vec<_> = std::fs::read_dir(dir).map_err(|e| e.to_string())?.map(|e| e.map(|e| e.file_name())).collect::<std::io::Result<_>>().map_err(|e| e.to_string())?;
    names.sort();
    for name in names {
        let name = name.to_str().ok_or("a name isn't UTF-8")?.to_string();
        let rel = format!("{prefix}{name}");
        let path = dir.join(&name);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            walk(&path, &format!("{rel}/"), out)?;
        } else if meta.is_file() {
            if out.len() >= MAX_FILES {
                return Err(format!("it has more than {MAX_FILES} files"));
            }
            // Its files are read back as its settings are: a key goes in its variables.
            if crate::source::secret_name(&rel) {
                return Err(format!("{rel} is named as a secret's: put its values in the service's variables"));
            }
            let text = String::from_utf8(std::fs::read(&path).map_err(|e| e.to_string())?).map_err(|_| format!("{rel} isn't UTF-8 text"))?;
            out.push((rel, text));
        } else {
            return Err(format!("{rel} is a link"));
        }
    }
    Ok(())
}

impl Apps {
    /// An upload to a function: refused unless it's one ([`files`]), before anything is stored.
    pub(crate) async fn check_function_upload(&self, source: &Source, upload: Option<&bytes::Bytes>, image: bool) -> Result<()> {
        let (Source::Upload { function: true }, Some(b)) = (source, upload) else { return Ok(()) };
        if image {
            return Err(Error::BadRequest(NOT_AN_IMAGE.into()));
        }
        let b = b.clone();
        tokio::task::spawn_blocking(move || files(&b)).await.map_err(|e| Error::Internal(e.to_string()))?.map(|_| ())
    }

    /// `GET …/environments/{env}/function`: the function's files as its newest upload in the
    /// environment has them (one still building, or the newest that built), for the editor:
    /// `{files: [{path, text}], deployment}`; no files before its first upload, nor when that
    /// upload isn't a function's (a service turned into one keeps its older folder uploads: the
    /// editor starts it afresh), which is told by its size before anything of it is read.
    pub async fn function_files(self: &Arc<Self>, service: &str, env: &str) -> Result<Value> {
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        if !matches!(svc.source, Source::Upload { function: true }) {
            return Err(Error::BadRequest(format!("{} isn't a function: its source is read from its deployments (…/deploys/{{dep}}/source)", svc.name)));
        }
        self.environment(service, env).await?;
        // A build that ends meanwhile keeps its bundle (as its source) or drops it: read again.
        for _ in 0..3 {
            let (sid, e) = (service.to_string(), env.to_string());
            let Some((dep, key)) = self.db(move |s| s.newest_bundle(&sid, &e)).await? else {
                return Ok(json!({ "files": [], "deployment": null }));
            };
            let none = || Ok(json!({ "files": [], "deployment": null }));
            let size = match &self.deps.objects {
                Some(o) => o.size(&key).await.map_err(|e| Error::Internal(e.to_string()))?,
                None => tokio::fs::metadata(self.cfg.home.join(&key)).await.ok().map(|m| m.len()),
            };
            let Some(size) = size else { continue };
            if size > MAX_BUNDLE_BYTES {
                return none();
            }
            let bytes = match &self.deps.objects {
                Some(o) => o.get(&key).await.map_err(|e| Error::Internal(e.to_string()))?,
                None => tokio::fs::read(self.cfg.home.join(&key)).await.ok().map(bytes::Bytes::from),
            };
            let Some(bytes) = bytes else { continue };
            let files = match tokio::task::spawn_blocking(move || files(&bytes)).await.map_err(|e| Error::Internal(e.to_string()))? {
                Ok(f) => f,
                Err(Error::BadRequest(_)) => return none(),
                Err(e) => return Err(e),
            };
            let files: Vec<Value> = files.into_iter().map(|(path, text)| json!({ "path": path, "text": text })).collect();
            return Ok(json!({ "files": files, "deployment": dep }));
        }
        Err(Error::Conflict("its newest upload moved while it was read: try again".into()))
    }
}
