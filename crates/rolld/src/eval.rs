//! `rolld --eval DIR`: roll secrets to try on one's own machine, in one command
//! (docs/secrets/getting-started.md, step 0).
//!
//! `DIR` is rolld's home. The first start makes it (0700) and writes a random deployment key
//! (`secrets.key`) and operator token (`admin.token`) into it (0600); a later start reuses them.
//! The node runs roll secrets and roll-access alone (`Products::resolve`), listens on loopback
//! only (`listen::loopback_only`), and prints its address and an `export` line for the CLI.
//!
//! It refuses anything it would otherwise have to choose between: a key or token from the
//! environment, a sealed start, `--home`, the edge, a listener off loopback, and a `DIR` that
//! holds anything but an earlier evaluation. Without `--eval`, none of this runs.

use crate::Args;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Written first in a directory this mode made: what tells an earlier evaluation from a directory
/// it must not touch.
const MARKER: &str = ".roll-eval";
const KEY: &str = "secrets.key";
const TOKEN: &str = "admin.token";

/// The evaluation a node runs: where it lives and its operator token (in memory; never logged).
pub struct Eval {
    dir: PathBuf,
    token: Zeroizing<String>,
}

impl Eval {
    pub fn token(&self) -> &str {
        &self.token
    }
}

/// Refuse what conflicts with `--eval`, before anything is written or bound; from here on no
/// listener goes off loopback.
pub fn check(args: &Args) -> anyhow::Result<()> {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    anyhow::ensure!(!set("ROLL_ADMIN_TOKEN"), "--eval makes its own operator token: unset ROLL_ADMIN_TOKEN");
    anyhow::ensure!(
        roll_secrets_wrap::Chosen::from_env(|k| std::env::var(k).ok()).map_err(anyhow::Error::msg)?.is_none(),
        "--eval makes its own deployment key: unset ROLL_SECRET_KEY and the key services' settings (ROLL_SECRET_KEY_KMS, …)"
    );
    anyhow::ensure!(!args.edge.enabled, "--eval runs on this machine alone: unset ROLL_EDGE");
    anyhow::ensure!(args.api.ip().is_loopback(), "--eval listens on loopback only: --api {} isn't (use 127.0.0.1:<port>)", args.api);
    args.products()?;
    crate::listen::loopback_only();
    Ok(())
}

/// Make or reuse the directory and take its key and token, once [`check`] passed and the
/// listeners are reserved; before anything reads the home.
pub fn open(args: &mut Args, dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    let reused = make_dir(&dir)?;
    let key = file(&dir, KEY, reused)?;
    let token = file(&dir, TOKEN, reused)?;
    args.deployment_key = Some(roll_keyring::DeploymentKeys::new(key, None, None).map_err(|e| anyhow::anyhow!("{}: {e}", dir.join(KEY).display()))?);
    args.key_source = Some(roll_secrets::KeySource::File);
    args.home = dir.clone();
    tracing::info!(dir = %dir.display(), reused, "evaluation mode (--eval): roll secrets and access, on loopback, with the key and operator token in this directory");
    args.evaluation = Some(Eval { dir, token });
    Ok(())
}

/// Make `dir` (0700), or take an empty one of this user's, or an earlier evaluation's (true).
fn make_dir(dir: &Path) -> anyhow::Result<bool> {
    let shown = dir.display();
    let meta = match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| anyhow::anyhow!("--eval {shown}: {e}"))?;
            write_new(&dir.join(MARKER), "rolld --eval\n")?;
            return Ok(false);
        }
        r => r.map_err(|e| anyhow::anyhow!("--eval {shown}: {e}"))?,
    };
    anyhow::ensure!(meta.is_dir(), "--eval {shown}: not a directory (give a new path, or an earlier --eval directory)");
    // SAFETY: geteuid has no preconditions.
    anyhow::ensure!(meta.uid() == unsafe { libc::geteuid() }, "--eval {shown}: another user owns it");
    if fs::symlink_metadata(dir.join(MARKER)).is_ok_and(|m| m.is_file()) {
        anyhow::ensure!(
            meta.mode() & 0o077 == 0,
            "--eval {shown}: others may read it (mode {:o}); `chmod 700 {shown}`, or give a new path",
            meta.mode() & 0o777
        );
        return Ok(true);
    }
    anyhow::ensure!(fs::read_dir(dir)?.next().is_none(), "--eval {shown}: not empty, and not an earlier --eval directory; give a new path");
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    write_new(&dir.join(MARKER), "rolld --eval\n")?;
    Ok(false)
}

/// `name` in `dir`: read back (0600, this user's), or made from 32 random bytes. An earlier
/// evaluation missing its key or token is made whole only when nothing was stored with it yet: a
/// new key would leave what was sealed with the lost one unreadable.
fn file(dir: &Path, name: &str, reused: bool) -> anyhow::Result<Zeroizing<String>> {
    let path = dir.join(name);
    let shown = path.display();
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            // SAFETY: geteuid has no preconditions.
            anyhow::ensure!(meta.is_file() && meta.uid() == unsafe { libc::geteuid() }, "--eval {shown}: not a file of this user's");
            anyhow::ensure!(meta.mode() & 0o077 == 0, "--eval {shown}: others may read it (mode {:o}); `chmod 600 {shown}`", meta.mode() & 0o777);
            let text = Zeroizing::new(fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("--eval {shown}: {e}"))?);
            Ok(Zeroizing::new(text.trim().to_string()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let fresh = fs::read_dir(dir)?.filter_map(Result::ok).all(|e| [MARKER, KEY, TOKEN].contains(&e.file_name().to_string_lossy().as_ref()));
            anyhow::ensure!(!reused || fresh, "--eval {}: an earlier evaluation without its {name}; what it stored can't be read again. Remove the directory to start over", dir.display());
            let mut bytes = Zeroizing::new([0u8; 32]);
            roll_crypto::random(&mut bytes[..]);
            let mut text = Zeroizing::new(String::with_capacity(65));
            for b in bytes.iter() {
                text.push(char::from_digit((b >> 4) as u32, 16).unwrap());
                text.push(char::from_digit((b & 15) as u32, 16).unwrap());
            }
            text.push('\n');
            write_new(&path, &text)?;
            Ok(Zeroizing::new(text.trim().to_string()))
        }
        Err(e) => Err(anyhow::anyhow!("--eval {shown}: {e}")),
    }
}

/// A new file, 0600 from the moment it exists, never one already there.
fn write_new(path: &Path, text: &str) -> anyhow::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map_err(|e| anyhow::anyhow!("--eval {}: {e}", path.display()))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

/// Once the API accepts: its address and the line the CLI's shell needs. The token itself only to
/// a terminal (the person's own, for a local trial); to anything else (a file, a pipe, a log
/// collector), the line reads it from the directory instead.
pub fn announce(e: &Eval, api: std::net::SocketAddr) {
    let url = format!("http://{api}");
    let token = if std::io::stdout().is_terminal() { e.token.to_string() } else { format!("\"$(cat {})\"", quoted(&e.dir.join(TOKEN))) };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "\nroll secrets, evaluation mode: everything is in {dir} (`rolld --eval {dir}` again reuses it)\n\
         API: {url}\n\
         In the shell you'll run `roll` from:\n\n\
         export ROLL_API_URL={url} ROLL_ADMIN_TOKEN={token}\n",
        dir = e.dir.display()
    );
    let _ = out.flush();
}

/// `path` in single quotes for a POSIX shell.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}
