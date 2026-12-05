//! A person lost rights in roll (docs/accounts.md, "Offboarding"): an admin or SCIM disabled them,
//! an admin made them no longer an admin, or they deleted their account. Sessions end in that
//! write, and tokens stop at their next use; what was handed out on their say and checks nobody
//! later (other products' leases, shares, sandboxes holding copied values) is other products' to
//! end. The write records it in an outbox (`account_offboardings`, one row per person), and the
//! hooks ([`Accounts::on_offboarded`]) run from it after the write, and again until each succeeds.
//! A re-enabled account gets nothing back: what was ended stays ended.
//!
//! One run holds one person at a time (`claim`), renewing it while their hooks run, so a slow hook
//! never lets another node take the person and run everything again. Each hook's success is kept
//! (`account_offboarding_hooks`) while the claim is held, so a retry runs only the hooks that
//! failed. A hook runs again only when its run lost the claim before keeping its success (a node
//! that died or stalled past [`CLAIM_MS`]): at least once, and once when nothing fails.

use crate::Accounts;
use code_sql::{Conn, OptionalExtension, params};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// Acts on someone who lost rights (`usr_…`) after the write. An error leaves it to be tried again.
pub type OnOffboarded = Box<dyn Fn(&str) -> std::result::Result<(), String> + Send + Sync>;

/// How long a run holds a person without renewing; it renews every third of that, and a person
/// whose hook failed is tried again once it lapses.
pub(crate) const CLAIM_MS: i64 = 60_000;

/// People one run takes on, one after another.
const PER_RUN: usize = 50;

/// Record in the write that changed them that `user` lost rights (again, if it was done): every
/// hook runs again, and a run still holding them keeps nothing more.
pub(crate) fn record(c: &Conn<'_>, user: &str, now: i64) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO account_offboardings (user_id, at, claimed_at, claim, done) VALUES (?, ?, NULL, NULL, 0)
         ON CONFLICT (user_id) DO UPDATE SET at = excluded.at, claimed_at = NULL, claim = NULL, done = 0",
        params![user, now],
    )?;
    c.execute("DELETE FROM account_offboarding_hooks WHERE user_id = ?", [user])?;
    Ok(())
}

impl Accounts {
    /// Run `f` for everyone who loses rights, after the write, until it succeeds. `hook` names it
    /// in the outbox (unique, and the same on every node and release): a retry skips the hooks
    /// that already succeeded for that person.
    pub fn on_offboarded(&self, hook: &str, f: OnOffboarded) {
        self.on_offboarded.write().unwrap_or_else(|e| e.into_inner()).push((hook.to_string(), f));
    }

    /// A shorter claim (tests).
    pub fn set_offboarding_claim(&self, ms: i64) {
        self.offboarding_claim_ms.store(ms.max(3), std::sync::atomic::Ordering::Relaxed);
    }

    /// Act on offboardings not yet done, one person at a time: each claimed in a write and renewed
    /// while their hooks run, each hook's success kept, done once every hook took it (unless it
    /// was recorded again meanwhile). A failed hook is tried again, alone, once the claim lapses.
    /// rolld also calls this every minute, for what failed or a crash left. Blocking.
    pub fn run_offboardings(&self) {
        let hooks = self.on_offboarded.read().unwrap_or_else(|e| e.into_inner());
        if hooks.is_empty() {
            return;
        }
        let claim_ms = self.offboarding_claim_ms.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..PER_RUN {
            let claim = hex::encode(crate::random::<16>());
            let Ok(now) = self.db.now_ms() else { return };
            let claimed = self.db.write(|c| {
                let Some(user) = c
                    .query_row("SELECT user_id FROM account_offboardings WHERE done = 0 AND (claimed_at IS NULL OR claimed_at < ?) ORDER BY at LIMIT 1", [now - claim_ms], |r| r.get::<_, String>(0))
                    .optional()?
                else {
                    return Ok::<_, code_sql::Error>(None);
                };
                c.execute("UPDATE account_offboardings SET claimed_at = ?, claim = ? WHERE user_id = ?", params![now, claim, user])?;
                let done: Vec<String> = c.query("SELECT hook FROM account_offboarding_hooks WHERE user_id = ?", [&user], |r| r.get(0))?;
                Ok(Some((user, done)))
            });
            let Ok(Some((user, done))) = claimed else { return };
            let ok = std::thread::scope(|s| {
                // Renewed while the hooks run; a claim lost meanwhile (recorded again, or a stall
                // past it) isn't renewed, and nothing more is kept under it.
                let (stop, stopped) = channel::<()>();
                let (held, by) = (&user, &claim);
                s.spawn(move || {
                    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis((claim_ms / 3) as u64)) {
                        if let Ok(now) = self.db.now_ms() {
                            let _ = self.db.write(|c| c.execute("UPDATE account_offboardings SET claimed_at = ? WHERE user_id = ? AND claim = ?", params![now, held, by]));
                        }
                    }
                });
                let mut ok = true;
                for (hook, f) in hooks.iter().filter(|(hook, _)| !done.contains(hook)) {
                    if let Err(e) = f(&user) {
                        tracing::warn!(%user, hook = %hook, error = %e, "accounts: an offboarded person's hook failed; it's tried again");
                        ok = false;
                        continue;
                    }
                    let kept = self.db.write(|c| {
                        if c.query_row("SELECT 1 FROM account_offboardings WHERE user_id = ? AND claim = ?", params![user, claim], |r| r.get::<_, i64>(0)).optional()?.is_none() {
                            return Ok::<_, code_sql::Error>(());
                        }
                        c.execute("INSERT INTO account_offboarding_hooks (user_id, hook) VALUES (?, ?) ON CONFLICT (user_id, hook) DO NOTHING", params![user, hook])?;
                        Ok(())
                    });
                    if let Err(e) = kept {
                        tracing::warn!(%user, hook = %hook, error = %e, "accounts: an offboarded person's hook ran, but keeping that failed; it may run again");
                        ok = false;
                    }
                }
                drop(stop);
                ok
            });
            // Only our claim: a row recorded again meanwhile has none, and runs again. A failure
            // keeps `claimed_at`, so the person is tried again once it lapses, not at once.
            let _ = self.db.write(|c| {
                if ok {
                    if c.execute("UPDATE account_offboardings SET done = 1, claim = NULL WHERE user_id = ? AND claim = ?", params![user, claim])? == 1 {
                        c.execute("DELETE FROM account_offboarding_hooks WHERE user_id = ?", [&user])?;
                    }
                } else {
                    c.execute("UPDATE account_offboardings SET claim = NULL WHERE user_id = ? AND claim = ?", params![user, claim])?;
                }
                Ok::<_, code_sql::Error>(())
            });
        }
    }
}
