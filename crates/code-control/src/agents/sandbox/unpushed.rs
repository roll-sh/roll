//! Before a temporary sandbox is deleted, roll looks on it for work that exists nowhere else
//! (docs/code/agents.md, "Roles"): changed files, commits no remote has and stashes, in the
//! repositories in its home. With any, it stays (asleep) and its owner is told what there is.
//!
//! The expiry sweep asks [`Code::unpushed`] about a sandbox past its end. The look wakes it, runs
//! [`LOOK`] on it through the runs service (`runs.rs`), which counts and changes nothing, and puts
//! it back to sleep at once. It counts as nobody's use of it: its lifetime goes on. What it found
//! stands until the sandbox is used again; it's in memory, and what makes it wait is in the
//! machine's record (`waiting`) too, so a restart doesn't wake it for a second look. Not for
//! one-time sandboxes ([`asks`]), nor one that failed or never connected: nothing was done there.

use super::store::{self, SandboxRow};
use super::{Desired, runs};
use crate::agents::store::{self as mirror, MachineRow};
use crate::{Code, Error};
use agent_proto::{MachineLifetime, RunRead, RunStream, SandboxRunStatus, SandboxStatus};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// Counts what isn't pushed: a line for each checkout with any (`name, changed files, commits,
/// stashes`, by tabs), then [`DONE`]. A worktree's commits count with its repository's, by every
/// worktree's HEAD and every branch. `refs/roll/pushed` is what roll pushed by address, which git
/// notes nowhere (`agent-host/src/git.rs`); a tag counts as pushed, as a tool cloned at one is.
pub(super) const LOOK: &str = r#"
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 LC_ALL=C
cd "$HOME" || exit 1
if command -v git >/dev/null; then
  find . -maxdepth 10 \( -name node_modules -o -name target -o -name .cargo -o -name .rustup -o -name .cache -o -name .npm \) -prune -o -name .git -print -prune 2>/dev/null | head -n 500 | while IFS= read -r g; do
    d=${g%/.git}
    common=$(git -C "$d" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || continue
    changed=$(git -C "$d" -c core.fsmonitor=false status --porcelain 2>/dev/null | head -n 10000 | wc -l)
    commits=0 stashes=0
    if [ -d "$g" ]; then
      heads=$(git -C "$d" worktree list --porcelain 2>/dev/null | sed -n 's/^HEAD //p' | grep -v '^0*$')
      commits=$(git -C "$d" rev-list --count --branches $heads --not --remotes --tags --glob='refs/roll/pushed/*' 2>/dev/null || echo 0)
      stashes=$(git -C "$d" stash list 2>/dev/null | wc -l)
    fi
    [ $((changed + commits + stashes)) -eq 0 ] || printf '%s\t%s\t%s\t%s\n' "$(basename "$(dirname "$common")")" $((changed)) $((commits)) $((stashes))
  done
fi
echo roll:done
"#;
const DONE: &str = "roll:done";

/// How `waiting` starts when there's work on it, and when roll couldn't look.
const HAS_WORK: &str = "it has work that isn't pushed";
const NOT_LOOKED: &str = "roll couldn't check it for work that isn't pushed";

/// How long a look may take on the sandbox, and with the wake.
const RUN_FOR: u32 = 120;
const LOOK_WITHIN: Duration = Duration::from_secs(8 * 60);
/// Looks going on at once on this node: each wakes a sandbox.
const AT_ONCE: usize = 2;
/// How long finding nothing holds: the sweep acts on it at its next look.
const CLEAN_FOR: i64 = 5 * 60_000;
/// A look that failed (every server full, the link dropped) is tried again after this, this often.
const AGAIN_AFTER: i64 = 3_600_000;
const TRIES: u32 = 3;
/// After it was used while it waited, this long unused before it's looked at again.
const SETTLED: i64 = 10 * 60_000;

/// Whether a sandbox with this lifetime is looked at: one made for an hour or two is one-time.
pub(crate) fn asks(l: MachineLifetime) -> bool {
    !matches!(l, MachineLifetime::IdleHours(..=2))
}

/// Whether `waiting` is one of this file's reasons.
pub(crate) fn is_reason(why: &str) -> bool {
    why.starts_with(HAS_WORK) || why.starts_with(NOT_LOOKED)
}

pub(crate) enum Unpushed {
    /// Being looked at, or to be looked at again later: nothing is decided yet.
    Looking,
    Nothing,
    /// Why it waits.
    Waits(String),
}

/// What's known of each machine past its end.
#[derive(Default)]
pub(crate) struct Looks(Mutex<HashMap<String, Look>>, OneAtATime);

struct OneAtATime(Arc<tokio::sync::Semaphore>);

impl Default for OneAtATime {
    fn default() -> Self {
        OneAtATime(Arc::new(tokio::sync::Semaphore::new(AT_ONCE)))
    }
}

struct Look {
    /// The end it was for: another one, another look.
    ends: i64,
    at: i64,
    tries: u32,
    found: Found,
    /// Its turn has come, and it isn't over.
    has_it: bool,
}

enum Found {
    Going,
    Failed,
    Nothing,
    Work(String),
}

impl Looks {
    /// A look is running its command on the machine: it isn't someone's.
    pub(crate) fn going(&self, machine_id: &str) -> bool {
        matches!(self.0.lock().get(machine_id), Some(Look { found: Found::Going, .. }))
    }

    /// A look has the machine, or waits for it to come up for that: it isn't put to sleep under it.
    pub(crate) fn has(&self, machine_id: &str) -> bool {
        self.0.lock().get(machine_id).is_some_and(|l| l.has_it)
    }

    pub(crate) fn forget(&self, machine_id: &str) {
        self.0.lock().remove(machine_id);
    }
}

impl Code {
    /// Whether a temporary machine past its end has work only it has. Starts a look when that
    /// isn't known.
    pub(crate) fn unpushed(&self, m: &MachineRow, now: i64) -> Unpushed {
        let Some(t) = m.temporary.as_ref().filter(|t| t.expired_at.is_none() && asks(t.lifetime)) else { return Unpushed::Nothing };
        if m.sandbox.is_none() || m.last_seen.is_none() || self.sandboxes.backend.is_none() {
            return Unpushed::Nothing;
        }
        let s = match store::by_machine(self.db.sql(), &m.id) {
            Ok(Some(s)) if s.status != SandboxStatus::Failed && s.desired != Desired::Deleted => s,
            Ok(_) => return Unpushed::Nothing,
            Err(e) => {
                tracing::warn!(machine = %m.id, error = %e, "machine expiry: reading its sandbox");
                return Unpushed::Looking;
            }
        };
        let ends = t.ends();
        let used = self.agents.touched(&m.id);
        let mut looks = self.agents.unpushed.0.lock();
        // What a restart forgot, and the record still says.
        if let Some(why) = t.waiting.as_ref().filter(|w| is_reason(w)) {
            looks.entry(m.id.clone()).or_insert_with(|| Look { ends, at: now, tries: 0, found: Found::Work(why.clone()), has_it: false });
        }
        let mut tries = 0;
        if let Some(l) = looks.get(&m.id).filter(|l| l.ends == ends) {
            match &l.found {
                Found::Going => return Unpushed::Looking,
                Found::Nothing if now - l.at < CLEAN_FOR => return Unpushed::Nothing,
                Found::Work(why) if !used.is_some_and(|u| u > l.at && now - u > SETTLED) => return Unpushed::Waits(why.clone()),
                Found::Failed if now - l.at < AGAIN_AFTER => return Unpushed::Looking,
                Found::Failed => tries = l.tries,
                _ => {}
            }
        }
        let Some(me) = self.me.upgrade() else { return Unpushed::Looking };
        looks.insert(m.id.clone(), Look { ends, at: now, tries, found: Found::Going, has_it: false });
        drop(looks);
        let m = m.clone();
        tokio::spawn(async move {
            let key = format!("{}{}", crate::cluster::AGENTS_KEY, m.owner_id);
            // The next owner looks again, so a handoff doesn't wait for this one.
            let found = match me.while_owner_yielding(&key, me.look(&m, &s)).await {
                Some(Ok(None)) => Found::Nothing,
                Some(Ok(Some(why))) => Found::Work(why),
                Some(Err(e)) => {
                    tracing::warn!(machine = %m.id, tries, error = %e, "machine expiry: looking for work that isn't pushed");
                    if tries + 1 < TRIES { Found::Failed } else { Found::Work(format!("{NOT_LOOKED}: it didn't answer")) }
                }
                // Another node's now.
                None => return me.agents.unpushed.forget(&m.id),
            };
            me.agents.unpushed.0.lock().insert(m.id.clone(), Look { ends, at: code_sql::now_ms(), tries: tries + 1, found, has_it: false });
        });
        Unpushed::Looking
    }

    /// Look at it, and leave it as it was: what's on it, in words.
    async fn look(self: &Arc<Self>, m: &MachineRow, was: &SandboxRow) -> anyhow::Result<Option<String>> {
        let _turn = self.agents.unpushed.1.0.clone().acquire_owned().await?;
        self.agents.unpushed.0.lock().get_mut(&m.id).into_iter().for_each(|l| l.has_it = true);
        let found = tokio::time::timeout(LOOK_WITHIN, self.look_on(m)).await;
        if let Err(e) = self.settle_back(m, was).await {
            tracing::warn!(sandbox = %was.id, error = %e, "putting a sandbox back to sleep after a look at it");
        }
        found?
    }

    async fn look_on(self: &Arc<Self>, m: &MachineRow) -> anyhow::Result<Option<String>> {
        let ran = match runs::ours(self, m, LOOK, RUN_FOR).await {
            Err(Error::Conflict(_)) => return Ok(Some(format!("{NOT_LOOKED}: its version of roll is too old for that"))),
            r => r.map_err(|e| anyhow::anyhow!("{e}"))?,
        };
        let out: String = ran.output.iter().filter(|o| o.stream == RunStream::Stdout).filter_map(|o| o.text.as_deref()).collect();
        anyhow::ensure!(ended(&ran) && out.trim_end().ends_with(DONE), "it ended {:?} with {:?}", ran.run.status, ran.run.exit_code);
        Ok(said(&out).map(|w| format!("{HAS_WORK}: {w}")))
    }

    /// Asleep or stopped again, unless something started on it meanwhile.
    async fn settle_back(&self, m: &MachineRow, was: &SandboxRow) -> code_sql::Result<()> {
        if !matches!(was.desired, Desired::Asleep | Desired::Stopped) {
            return Ok(());
        }
        let db = self.db.sql();
        let used = mirror::machine(db, &m.id)?.and_then(|n| n.temporary).map(|t| t.used_at) != m.temporary.as_ref().map(|t| t.used_at);
        if used || mirror::machine_busy(db, &m.id)? {
            return Ok(());
        }
        if was.desired == Desired::Asleep {
            store::sleep(db, &was.id, code_sql::now_ms())?;
        } else {
            let hub = self.agents.hub(&m.owner_id);
            let _order = hub.order.lock().await;
            if let Some((_, Some(m))) = store::set_desired(db, &m.owner_id, &was.id, Desired::Stopped)? {
                self.publish_machine(&m);
            }
        }
        self.kick_sandbox(&m.owner_id, &was.id);
        Ok(())
    }
}

fn ended(r: &RunRead) -> bool {
    r.run.status == SandboxRunStatus::Exited && r.run.exit_code == Some(0)
}

/// [`LOOK`]'s lines in words, by repository: "web (3 changed files, 2 commits), api (1 stash) and 2
/// more". The sandbox wrote them: only names' plain characters and numbers are read.
fn said(out: &str) -> Option<String> {
    let mut by: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    for line in out.lines().take(1000) {
        let mut f = line.split('\t');
        let (Some(name), Some(a), Some(b), Some(c), None) = (f.next(), f.next(), f.next(), f.next(), f.next()) else { continue };
        let (Ok(a), Ok(b), Ok(c)) = (a.parse::<u32>(), b.parse::<u32>(), c.parse::<u32>()) else { continue };
        let name: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(40).collect();
        let n = by.entry(if name.is_empty() { "a repository".into() } else { name }).or_default();
        for (n, more) in n.iter_mut().zip([a, b, c]) {
            *n += u64::from(more);
        }
    }
    by.retain(|_, n| n.iter().any(|n| *n > 0));
    let many = |n: u64, one: &str, more: &str| (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { more }));
    let words: Vec<String> = by
        .iter()
        .take(3)
        .map(|(name, [files, commits, stashes])| {
            let what: Vec<String> = [many(*files, "changed file", "changed files"), many(*commits, "commit", "commits"), many(*stashes, "stash", "stashes")].into_iter().flatten().collect();
            format!("{name} ({})", what.join(", "))
        })
        .collect();
    let more = by.len().saturating_sub(3);
    match words.len() {
        0 => None,
        _ if more > 0 => Some(format!("{} and {more} more", words.join(", "))),
        _ => Some(words.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"]).args(args).current_dir(dir).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
        assert!(ok.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    }

    fn look(home: &Path) -> Option<String> {
        let out = Command::new("sh").args(["-c", LOOK]).env("HOME", home).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        assert!(out.ends_with("roll:done\n"), "{out}");
        said(&out)
    }

    #[test]
    fn only_work_that_is_nowhere_else_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let (home, remote) = (dir.path().join("home"), dir.path().join("remote"));
        let (web, tree) = (home.join("roll/web"), home.join(".local/share/roll/agent/worktrees/web/thr_1"));
        std::fs::create_dir_all(&home).unwrap();
        git(dir.path(), &["init", "-q", "--bare", "remote"]);
        assert_eq!(look(&home), None, "a home with no repository");
        git(&home, &["clone", "-q", remote.to_str().unwrap(), "roll/web"]);
        let commit = |at: &Path, f: &str| {
            std::fs::write(at.join(f), f).unwrap();
            git(at, &["add", "."]);
            git(at, &["commit", "-qm", f]);
        };
        commit(&web, "a");
        git(&web, &["push", "-q", "origin", "HEAD"]);
        assert_eq!(look(&home), None, "all of it is pushed");

        // A thread's worktree: its commit, until roll pushed it by address and noted that.
        git(&web, &["worktree", "add", "-q", "-b", "roll/one", tree.to_str().unwrap()]);
        commit(&tree, "b");
        assert_eq!(look(&home).as_deref(), Some("web (1 commit)"));
        git(&tree, &["push", "-q", "--", remote.to_str().unwrap(), "HEAD:refs/heads/roll/one"]);
        git(&tree, &["update-ref", "refs/roll/pushed/roll/one", "HEAD"]);
        assert_eq!(look(&home), None);

        std::fs::write(tree.join("c"), "c").unwrap();
        std::fs::write(web.join("a"), "changed").unwrap();
        git(&web, &["stash", "-q"]);
        git(&home, &["init", "-q", "notes"]);
        commit(&home.join("notes"), "n");
        assert_eq!(look(&home).as_deref(), Some("notes (1 commit), web (1 changed file, 1 stash)"));
    }

    #[test]
    fn what_the_sandbox_writes_is_only_names_and_numbers() {
        assert_eq!(said("a<b>\t1\t0\t0\nb\t0\t0\t0\nnonsense\nc\tx\t1\t1\nroll:done\n").as_deref(), Some("ab (1 changed file)"));
        assert_eq!(said("a\t2\t0\t0\nb\t0\t2\t0\nc\t0\t0\t2\nd\t1\t0\t0\ne\t1\t0\t0\n").as_deref(), Some("a (2 changed files), b (2 commits), c (2 stashes) and 2 more"));
    }
}
