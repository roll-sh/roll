//! `roll secrets agent --write`, `--render` and `--on-render` (docs/secrets.md, "A local agent"):
//! the agent's own folder, and the folders its templates name, as files, for apps that read only a
//! file, as Vault Agent's and Infisical's agent's templates are used. Every file is rendered from
//! one read of each folder it reads, written again (a new file renamed over it) only when what it
//! holds changes, and removed when roll refuses one of them. `--on-render` runs a command once a burst of changes has settled (Vault Agent's
//! `command`, Infisical's `execute`), with no shell, no value and only the paths that changed.

use super::{Access, Folder, READ_TIMEOUT, Read, Store, refused, unresolved};
use crate::secrets::agent_template::{Template, Values};
use std::collections::BTreeMap;
use crate::secrets::mount::Format;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The most files one agent writes (`--write` and every `--render`).
pub(super) const MAX_OUTPUTS: usize = 32;
/// The most folders one agent's files read: its own and every one its templates name.
pub(super) const MAX_FOLDERS: usize = 16;
/// `--on-render` waits until the files have been still this long, so a burst of changes runs it once…
const QUIET: Duration = Duration::from_secs(2);
/// …but no longer than this after the burst's first change.
const MOST: Duration = Duration::from_secs(10);
/// How long `--on-render`'s command may run before it's killed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// The variable `--on-render`'s command finds the files that changed in, as `PATH` lists folders.
const RENDERED: &str = "ROLL_RENDERED";

/// What a file holds: the folder as dotenv or JSON, or a template rendered.
pub(super) enum Render {
    Format(Format),
    Template(Template),
}

/// One file the agent writes. No `Debug`: it holds what it wrote.
pub(super) struct Output {
    file: PathBuf,
    /// How messages name it: `--write FILE`, `--render TEMPLATE=FILE`.
    flag: String,
    render: Render,
    /// What the file holds now (the agent holds the values in memory anyway).
    last: Option<Zeroizing<String>>,
    /// The agent removed it (roll refused the folder): writing it again is a change.
    removed: bool,
    /// The dotenv format's names left out (steering programs) were named once.
    told: AtomicBool,
    /// The names a template's range left out, as last said (said again when they change).
    left_out: Vec<String>,
    /// Where in [`Writer::folders`] the agent's own folder is, when this file reads it.
    own: Option<usize>,
    /// Where each folder its template names is in [`Writer::folders`], in the template's order.
    named: Vec<usize>,
}

impl Output {
    pub(super) fn new(file: PathBuf, flag: String, render: Render) -> Output {
        Output { file, flag, render, last: None, removed: false, told: AtomicBool::new(false), left_out: vec![], own: None, named: vec![] }
    }

    pub(super) fn file(&self) -> &Path {
        &self.file
    }

    /// Whether it reads the agent's own folder: dotenv and JSON do, a template when a tag does.
    pub(super) fn reads_own(&self) -> bool {
        match &self.render {
            Render::Format(_) => true,
            Render::Template(t) => t.reads_own(),
        }
    }

    /// The folders its template names.
    pub(super) fn named(&self) -> Vec<Folder> {
        match &self.render {
            Render::Format(_) => vec![],
            Render::Template(t) => t.folders().iter().map(|n| Folder { env: n.env.clone(), path: n.path.clone() }).collect(),
        }
    }

    /// Every folder it reads, as indices into [`Writer::folders`].
    fn reads(&self) -> impl Iterator<Item = usize> + '_ {
        self.own.into_iter().chain(self.named.iter().copied())
    }
}

/// One folder's read in a pass.
enum Got {
    Ok(Arc<Read>),
    /// A key doesn't resolve, or roll gave no answer: why (naming the folder). The files keep what
    /// they had.
    Not(String),
    /// roll refused it: roll's message. The files that read it are removed.
    Refused(String),
}

/// The agent's files, and the command run after they change.
pub(super) struct Writer {
    store: Arc<Store>,
    /// Every folder the files read, each once: the agent's own first, when one reads it.
    folders: Vec<Folder>,
    /// Which of them is the agent's own.
    own: Option<usize>,
    outputs: Vec<Output>,
    access: Access,
    /// Whether every file holds the folder (`/health` waits on it).
    written: Arc<AtomicBool>,
    on_render: Option<Arc<OnRender>>,
    /// Files replaced with something else since the command last ran.
    pending: Vec<PathBuf>,
    /// When the pending burst's first and last change were.
    burst: Option<(Instant, Instant)>,
}

impl Writer {
    /// `own`: the agent's own folder, when a file reads it ([`Output::reads_own`]).
    pub(super) fn new(store: Arc<Store>, own: Option<Folder>, mut outputs: Vec<Output>, access: Access, on_render: Option<Arc<OnRender>>) -> Writer {
        let mut folders: Vec<Folder> = own.into_iter().collect();
        let own = (!folders.is_empty()).then_some(0);
        let mut at = |f: Folder| match folders.iter().position(|g| *g == f) {
            Some(i) => i,
            None => {
                folders.push(f);
                folders.len() - 1
            }
        };
        for o in &mut outputs {
            o.own = if o.reads_own() { own } else { None };
            o.named = o.named().into_iter().map(&mut at).collect();
        }
        Writer { store, folders, own, outputs, access, written: Default::default(), on_render, pending: vec![], burst: None }
    }

    /// Every folder the files read (`/health` answers for them).
    pub(super) fn folders(&self) -> &[Folder] {
        &self.folders
    }

    /// Set once every file holds the folder, cleared when roll's refusal removes them.
    pub(super) fn written(&self) -> Arc<AtomicBool> {
        self.written.clone()
    }

    /// Reads each folder once (from memory while it's fresh) and writes each file whose rendering
    /// differs from what it holds; removes the files that read a folder roll refuses. A template
    /// naming a key a folder hasn't got is a problem (which file, which folder, which keys), and
    /// that file keeps what it had; the others are written. At `start`, a folder a template names
    /// that roll refuses, or that holds no key at all (none there, or a typo), is a problem too,
    /// and nothing is written.
    pub(super) async fn pass(&mut self, start: bool) -> Vec<String> {
        let reads = futures::future::join_all(self.folders.iter().map(|f| tokio::time::timeout(READ_TIMEOUT, self.store.read(f)))).await;
        let got: Vec<Got> = reads
            .into_iter()
            .zip(&self.folders)
            .map(|(r, f)| match r {
                Ok(Ok(r)) if r.problems.is_empty() => Got::Ok(r),
                Ok(Ok(r)) => Got::Not(unresolved(f, &r)),
                Ok(Err(e)) if refused(&e) => Got::Refused(format!("{e:#}")),
                Ok(Err(e)) => Got::Not(format!("{f}: {e:#}")),
                Err(_) => Got::Not(format!("{f}: no answer from roll in {} s", READ_TIMEOUT.as_secs())),
            })
            .collect();
        let mut problems = vec![];
        if start {
            for (i, (f, g)) in self.folders.iter().zip(&got).enumerate().filter(|(i, _)| Some(*i) != self.own) {
                let flags = self.flags_reading(i);
                match g {
                    Got::Refused(e) => problems.push(format!("{flags}: roll refused {f} ({e})")),
                    Got::Ok(r) if r.values.is_empty() && r.withheld.is_empty() => problems.push(format!("{flags}: {f} has no keys (no such folder, or an empty one)")),
                    _ => {}
                }
            }
            if !problems.is_empty() {
                return problems;
            }
        }
        for (i, g) in got.iter().enumerate() {
            if let Got::Not(why) = g {
                eprintln!("roll secrets agent: {}: {why}; the files keep what they had", self.flags_reading(i));
            }
        }
        let now = Instant::now();
        let empty = BTreeMap::new();
        for o in &mut self.outputs {
            let refused_at = o.reads().find(|i| matches!(got[*i], Got::Refused(_)));
            if let Some(i) = refused_at {
                let (f, file) = (&self.folders[i], o.file.display().to_string());
                let Got::Refused(e) = &got[i] else { unreachable!() };
                match std::fs::remove_file(&o.file) {
                    Ok(()) => {
                        eprintln!("roll secrets agent: roll refused {f} ({e}); removed {file}");
                        o.removed = true;
                    }
                    Err(x) if x.kind() == std::io::ErrorKind::NotFound => eprintln!("roll secrets agent: {}: roll refused {f} ({e})", o.flag),
                    Err(x) => eprintln!("roll secrets agent: roll refused {f} ({e}), and removing {file} failed: {x}"),
                }
                o.last = None;
                continue;
            }
            let reads: Option<Vec<&Read>> = o.reads().map(|i| if let Got::Ok(r) = &got[i] { Some(&**r) } else { None }).collect();
            let Some(reads) = reads else { continue };
            fn values(r: &Read) -> Values<'_> {
                Values { values: &r.values, withheld: &r.withheld }
            }
            let (own, named) = match o.own {
                Some(_) => (values(reads[0]), reads[1..].iter().map(|r| values(r)).collect::<Vec<_>>()),
                None => (Values { values: &empty, withheld: &[] }, reads.iter().map(|r| values(r)).collect()),
            };
            let text = Zeroizing::new(match &o.render {
                Render::Format(format) => crate::secrets::mount::render(own.values, *format, &[], &o.told),
                Render::Template(t) => {
                    let left: Vec<String> = t
                        .ranges()
                        .into_iter()
                        .flat_map(|at| {
                            let (v, f) = match at {
                                None => (own, o.own.map(|i| &self.folders[i])),
                                Some(n) => (named[n], Some(&self.folders[o.named[n]])),
                            };
                            let f = f.map(ToString::to_string).unwrap_or_default();
                            v.values.keys().filter(|k| crate::sys::steers_here(k)).map(move |k| if at.is_none() { k.clone() } else { format!("{k} ({f})") }).collect::<Vec<_>>()
                        })
                        .collect();
                    if !left.is_empty() && left != o.left_out {
                        eprintln!("roll secrets agent: {}: its range leaves out names that steer this machine's programs (a tag naming one renders it): {}", o.flag, left.join(", "));
                    }
                    o.left_out = left;
                    match t.render(own, &named) {
                        Ok(text) => text,
                        Err(why) => {
                            problems.push(format!("{}: {why}", o.flag));
                            continue;
                        }
                    }
                }
            });
            if o.last.as_ref().is_some_and(|l| **l == *text) {
                continue;
            }
            // A change replaces what was there: what this agent wrote, a file it removed, or at
            // start one another run left (never a file made where none was).
            let changed = o.last.is_some() || o.removed || differs_on_disk(&o.file, &text);
            match write_atomic(&o.file, &text, self.access) {
                Ok(()) => {
                    let from = o.reads().map(|i| self.folders[i].to_string()).collect::<Vec<_>>().join(", ");
                    eprintln!("roll secrets agent: wrote {} ({from})", o.file.display());
                    o.last = Some(text);
                    o.removed = false;
                    if changed && self.on_render.is_some() {
                        if !self.pending.contains(&o.file) {
                            self.pending.push(o.file.clone());
                        }
                        self.burst = Some((self.burst.map_or(now, |b| b.0), now));
                    }
                }
                Err(e) => eprintln!("roll secrets agent: {}: {e:#}", o.flag),
            }
        }
        self.written.store(self.outputs.iter().all(|o| o.last.is_some()), Ordering::SeqCst);
        problems
    }

    /// The flags of the files that read folder `i`.
    fn flags_reading(&self, i: usize) -> String {
        self.outputs.iter().filter(|o| o.reads().any(|j| j == i)).map(|o| o.flag.as_str()).collect::<Vec<_>>().join(", ")
    }

    /// When `--on-render` runs next: once the burst has been still for [`QUIET`], or [`MOST`] after
    /// it began.
    fn due(&self) -> Option<tokio::time::Instant> {
        let (first, last) = self.burst?;
        Some(tokio::time::Instant::from_std((last + QUIET).min(first + MOST)))
    }

    /// A pass each time a kept folder changes, and every 30 s (a folder roll stopped confirming is
    /// read again, and one that failed is tried again); `--on-render` when a burst settles.
    pub(super) async fn run(mut self) {
        let mut changes = self.store.changes.subscribe();
        loop {
            let due = self.due();
            tokio::select! {
                _ = changes.changed() => self.pass_logged().await,
                _ = tokio::time::sleep(Duration::from_secs(30)) => self.pass_logged().await,
                _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                    self.burst = None;
                    let files = std::mem::take(&mut self.pending);
                    if let Some(cmd) = &self.on_render {
                        cmd.run(&files).await;
                    }
                }
            }
        }
    }

    async fn pass_logged(&mut self) {
        for why in self.pass(false).await {
            eprintln!("roll secrets agent: {why}; the file keeps what it had");
        }
    }
}

/// Whether `file` holds something other than `text`: false when there's no file. Reads at most one
/// byte more than `text`.
fn differs_on_disk(file: &Path, text: &str) -> bool {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(file) else { return false };
    let mut held = Zeroizing::new(Vec::with_capacity(text.len() + 1));
    match f.take(text.len() as u64 + 1).read_to_end(&mut held) {
        Ok(_) => held.as_slice() != text.as_bytes(),
        Err(_) => true,
    }
}

/// `text` in `file`: a new file beside it, 0600 or as `access` says (owner-only on Windows), renamed
/// over the old one, so a reader sees the old file or the new one, never part of one. Synced before
/// the rename, and on Unix its directory after, so a crash leaves one of them whole.
pub(super) fn write_atomic(file: &Path, text: &str, access: Access) -> anyhow::Result<()> {
    use anyhow::Context;
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir).with_context(|| format!("writing next to {}", file.display()))?;
    #[cfg(unix)]
    access.apply(tmp.as_file(), file)?;
    #[cfg(not(unix))]
    let _ = access;
    #[cfg(windows)]
    crate::sys::acl::private(tmp.as_file()).with_context(|| format!("making {} private", tmp.path().display()))?;
    std::io::Write::write_all(&mut tmp, text.as_bytes()).and_then(|()| tmp.as_file().sync_all()).with_context(|| format!("writing {}", file.display()))?;
    tmp.persist(file).with_context(|| format!("writing {}", file.display()))?;
    #[cfg(unix)]
    std::fs::File::open(dir).and_then(|d| d.sync_all()).with_context(|| format!("syncing {}", dir.display()))?;
    Ok(())
}

/// `--on-render`'s command: its words, run with no shell, one run at a time (the files' and the
/// certificates' changes share it).
pub(super) struct OnRender {
    argv: Vec<String>,
    running: tokio::sync::Mutex<()>,
}

impl OnRender {
    /// The command line split into words as a shell would, without one: spaces separate words, `'…'`
    /// is literal, `"…"` too but for `\"`, `\\`, `\$` and `` \` ``, and `\` escapes the next
    /// character (on Windows `\` is a path's and literal). Expansions, pipes and redirections (`$`,
    /// `` ` ``, `|`, `&`, `;`, `<`, `>`, `(`, `)` outside quotes) are refused, saying to write the
    /// shell: `sh -c '…'`. Every file it'll be told about must fit [`RENDERED`].
    pub(super) fn parse(line: &str, files: &[&Path]) -> anyhow::Result<OnRender> {
        let argv = split(line).map_err(|why| anyhow::anyhow!("--on-render: {why}"))?;
        anyhow::ensure!(!argv.is_empty(), "--on-render: a command, as `kill -HUP 1` or `sh -c '…'`");
        if let Err(e) = std::env::join_paths(files) {
            anyhow::bail!("--on-render: the files are listed in {RENDERED} as PATH lists folders, and one of them can't be ({e})");
        }
        Ok(OnRender { argv, running: Default::default() })
    }

    /// Runs the command for `files` (each replaced with something else): `ROLL_RENDERED` lists them,
    /// and it gets this process's environment without roll's credentials or what a workload
    /// identity's login reads ([`crate::sys::IDENTITY_LOGIN_INPUTS`]), no input, and no value. It
    /// runs as the agent's user, though: what that user can read (a request token's file), it can.
    /// The agent is non-dumpable on Linux, so it can't read the agent's environment or memory.
    /// Its output goes nowhere; its exit status is logged. Killed (its process group, on Unix)
    /// after [`COMMAND_TIMEOUT`].
    pub(super) async fn run(&self, files: &[PathBuf]) {
        let _one = self.running.lock().await;
        let name = &self.argv[0];
        let listed = files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
        let mut cmd = tokio::process::Command::new(crate::sys::program(name));
        cmd.args(&self.argv[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
        for k in crate::sys::roll_credentials(&|_| false) {
            cmd.env_remove(k);
        }
        for k in crate::sys::IDENTITY_LOGIN_INPUTS {
            cmd.env_remove(k);
        }
        cmd.env(RENDERED, std::env::join_paths(files).unwrap_or_default());
        #[cfg(unix)]
        cmd.process_group(0);
        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("roll secrets agent: --on-render: {listed} changed, and {name} didn't start: {e}");
                return;
            }
        };
        match tokio::time::timeout(COMMAND_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => eprintln!("roll secrets agent: --on-render: {listed} changed; {name} ended with {status} in {} ms", started.elapsed().as_millis()),
            Ok(Err(e)) => eprintln!("roll secrets agent: --on-render: {listed} changed; waiting on {name}: {e}"),
            Err(_) => {
                // Its group: what it started too (it isn't reaped yet, so the id is still its).
                #[cfg(unix)]
                if let Some(pid) = child.id().and_then(|p| libc::pid_t::try_from(p).ok()) {
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
                let _ = child.kill().await;
                eprintln!("roll secrets agent: --on-render: {listed} changed; {name} didn't end in {} s, killed", COMMAND_TIMEOUT.as_secs());
            }
        }
    }
}

/// A command line's words ([`OnRender::parse`]), or why it can't be split.
fn split(line: &str) -> Result<Vec<String>, String> {
    let escapes = !cfg!(windows);
    let (mut words, mut word, mut in_word) = (vec![], String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("a ' that isn't closed".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if escapes => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => word.push(c),
                            Some(c) => word.extend(['\\', c]),
                            None => return Err("a \" that isn't closed".into()),
                        },
                        Some(c) => word.push(c),
                        None => return Err("a \" that isn't closed".into()),
                    }
                }
            }
            '\\' if escapes => {
                in_word = true;
                word.push(chars.next().ok_or("a \\ with nothing after it")?);
            }
            '$' | '`' | '|' | '&' | ';' | '<' | '>' | '(' | ')' => {
                return Err(format!("{c} outside quotes: the command runs with no shell, so nothing expands, pipes or redirects. Write the shell if you want one: sh -c '…'"));
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words as a shell would split them, quotes kept literal, and anything a shell would do
    /// refused, never passed on as a word.
    #[test]
    fn a_command_line_splits_without_a_shell() {
        assert_eq!(split("kill -HUP 1").unwrap(), ["kill", "-HUP", "1"]);
        assert_eq!(split(r#"sh -c 'kill -HUP "$(cat /run/app.pid)"'"#).unwrap(), ["sh", "-c", r#"kill -HUP "$(cat /run/app.pid)""#]);
        assert_eq!(split(r#"  touch "a b" ''  "#).unwrap(), ["touch", "a b", ""]);
        #[cfg(not(windows))]
        assert_eq!(split(r#"echo a\ b "x\"y\n""#).unwrap(), ["echo", "a b", "x\"y\\n"]);
        for (line, says) in [("kill -HUP $PID", "$ outside quotes"), ("a | b", "| outside"), ("a > f", "> outside"), ("a 'b", "isn't closed"), ("a \"b", "isn't closed")] {
            let e = split(line).unwrap_err();
            assert!(e.contains(says), "{line}: {e}");
        }
        assert!(split("   ").unwrap().is_empty());
    }
}
