//! SAVE, BGSAVE and BGREWRITEAOF. Durability is the platform's log, so these only keep Valkey's
//! bookkeeping: a background "child" runs from the command until the next cron tick, like a fork
//! that finishes before serverCron notices, with the same replies and INFO fields.

use super::*;
use crate::engine::{Engine, Mode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildKind {
    Rdb,
    Aof,
}

#[derive(Debug)]
pub struct Child {
    pub kind: ChildKind,
    /// Unix seconds.
    pub start: i64,
    pub dirty_before: u64,
    pub keys: u64,
    /// When the work is done (ms): `rdb-key-save-delay` per key.
    pub end_ms: i64,
    /// Killed by FLUSHALL: reaped without counting as a save.
    pub killed: bool,
}

/// `server.aof_state`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AofState {
    #[default]
    Off,
    WaitRewrite,
    On,
}

#[derive(Debug)]
pub struct Persist {
    pub child: Option<Child>,
    pub aof: AofState,
    pub bgsave_scheduled: bool,
    pub aof_rewrite_scheduled: bool,
    pub rdb_last_time: i64,
    pub aof_last_time: i64,
    pub aof_rewrites: u64,
    pub total_forks: u64,
    pub latest_fork_us: u64,
    /// Keys loaded and expired keys skipped by the last load (`rdb_last_load_keys_*`).
    pub last_load: (u64, u64),
}

impl Default for Persist {
    fn default() -> Self {
        Self {
            child: None,
            aof: AofState::Off,
            bgsave_scheduled: false,
            aof_rewrite_scheduled: false,
            rdb_last_time: -1,
            aof_last_time: -1,
            aof_rewrites: 0,
            total_forks: 0,
            latest_fork_us: 0,
            last_load: (0, 0),
        }
    }
}

impl Persist {
    pub fn in_progress(&self, kind: ChildKind) -> bool {
        self.child.as_ref().is_some_and(|c| c.kind == kind)
    }

    /// FLUSHALL kills a background save: it's reaped at the next cron without effect.
    pub fn kill_rdb(&mut self, now_ms: i64) {
        if let Some(c) = self.child.as_mut().filter(|c| c.kind == ChildKind::Rdb) {
            c.killed = true;
            c.end_ms = now_ms;
        }
    }

    /// Seconds the running child of `kind` has taken so far, or -1.
    pub fn current_time(&self, kind: ChildKind, now_s: i64) -> i64 {
        self.child.as_ref().filter(|c| c.kind == kind).map_or(-1, |c| now_s - c.start)
    }
}

impl Engine {
    /// The dataset as an RDB file, the bytes Valkey's SAVE writes: aux fields, the function
    /// libraries, then every database with expiries and each key's idle time
    /// (LRU/LRM policies) or frequency counter (LFU policies).
    pub fn write_rdb(&self, out: &mut Vec<u8>, now: i64) -> std::io::Result<()> {
        use crate::config::Policy;
        use crate::rdb::{Lru, RdbWriter};
        let policy = self.cfg.maxmemory_policy;
        let lfu = policy.is_lfu();
        let idle = matches!(policy, Policy::AllKeysLru | Policy::VolatileLru);
        let ctime = (now / 1000).to_string();
        let used = self.used_memory().to_string();
        let aux = [
            ("valkey-ver", super::server::VALKEY_VERSION),
            ("redis-bits", "64"),
            ("ctime", &ctime),
            ("used-mem", &used),
            ("aof-base", "0"),
        ];
        let mut w = RdbWriter::new(out, &aux)?;
        for code in self.scripting.library_codes() {
            w.function(&code)?;
        }
        for (i, db) in self.dbs.iter().enumerate() {
            if db.is_empty() {
                continue;
            }
            w.begin_db(i, db.len() as u64, db.expires() as u64)?;
            for (k, e) in db.keys.iter() {
                if e.expired(now) {
                    continue;
                }
                let lru = if lfu {
                    Lru::Freq(self.lfu_counter(&e, now).min(255) as u8)
                } else if idle {
                    Lru::Idle(Engine::idle_secs(&e, now))
                } else {
                    Lru::None
                };
                w.entry(k, e, lru)?;
            }
        }
        w.finish()?;
        Ok(())
    }

    /// `rdbLoad` into the current dataset: the file is parsed first (a bad one changes nothing),
    /// then its libraries are added and its keys inserted, tables sized by the file's RESIZEDB.
    /// A primary skips keys that have expired. A key or library that exists already is an error
    /// (after the libraries, part of the keys may be in), unless `merge` (`RDBFLAGS_ALLOW_DUP`):
    /// then the file's version replaces it.
    pub fn read_rdb(&mut self, data: &[u8], merge: bool, now: i64) -> Result<(), crate::rdb::RdbError> {
        use crate::rdb::{LoadItem, RdbError};
        let cfg = self.cfg.clone();
        let (mut entries, mut functions, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
        let keep_expired = self.replica;
        crate::rdb::load_snapshot(data, &cfg, |it| {
            match it {
                LoadItem::Function(code) => functions.push(code),
                LoadItem::Entry { db, key, entry } => entries.push((db, key, entry)),
                LoadItem::ResizeDb { db, keys, expires } => sizes.push((db, keys, expires)),
                _ => {}
            }
            Ok::<(), RdbError>(())
        })?;
        let policy = if merge { super::scripting::RestorePolicy::Replace } else { super::scripting::RestorePolicy::Append };
        self.scripting.restore_libraries(&functions, policy).map_err(|_| RdbError::Corrupt("function library already exists"))?;
        for (i, keys, expires) in sizes {
            if let Some(d) = self.dbs.get_mut(i) {
                d.keys.expand(keys as usize);
                d.keys.expires_expand(expires as usize);
            }
        }
        let (mut loaded, mut expired) = (0, 0);
        for (i, key, entry) in entries {
            if !keep_expired && entry.expired(now) {
                expired += 1;
                continue;
            }
            let d = &mut self.dbs[i];
            if d.keys.contains_key(&key[..]) {
                if !merge {
                    return Err(RdbError::Corrupt("duplicate key"));
                }
                d.remove(&key);
            }
            d.insert_new(&key, entry);
            loaded += 1;
        }
        self.persist.last_load = (loaded, expired);
        Ok(())
    }

    fn fork(&mut self, kind: ChildKind, now_ms: i64) {
        let started = std::time::Instant::now();
        let keys: u64 = self.dbs.iter().map(|d| d.len() as u64).sum();
        let end_ms = now_ms + (keys as i64).saturating_mul(self.cfg.rdb_key_save_delay.max(0)) / 1000;
        let dirty_before = self.dirty();
        let p = &mut self.persist;
        if kind == ChildKind::Rdb {
            self.stats.rdb_saves += 1;
        } else {
            p.aof_rewrites += 1;
        }
        p.child = Some(Child { kind, start: now_ms / 1000, dirty_before, keys, end_ms, killed: false });
        p.total_forks += 1;
        p.latest_fork_us = started.elapsed().as_micros().max(1) as u64;
    }

    /// `rewriteAppendOnlyFileBackground`: false when a child runs.
    fn aof_rewrite(&mut self, now_ms: i64) -> bool {
        if self.persist.child.is_some() {
            return false;
        }
        self.persist.aof_rewrite_scheduled = false;
        self.fork(ChildKind::Aof, now_ms);
        true
    }

    /// `startAppendOnly`: a rewrite now (replacing a running one), or scheduled behind another
    /// child or a transaction.
    fn start_append_only(&mut self, now_ms: i64, in_exec: bool) -> bool {
        let p = &mut self.persist;
        p.aof = AofState::WaitRewrite;
        if p.child.as_ref().is_some_and(|c| c.kind != ChildKind::Aof) || in_exec {
            p.aof_rewrite_scheduled = true;
            return true;
        }
        if p.in_progress(ChildKind::Aof) {
            p.child = None;
        }
        if !self.aof_rewrite(now_ms) {
            self.persist.aof = AofState::Off;
            return false;
        }
        true
    }

    /// `stopAppendOnly`: the rewrite is abandoned.
    fn stop_append_only(&mut self) {
        let p = &mut self.persist;
        p.aof = AofState::Off;
        p.aof_rewrite_scheduled = false;
        if p.in_progress(ChildKind::Aof) {
            p.child = None;
        }
    }

    /// serverCron's part: a scheduled rewrite, finishing the running child, the
    /// `save` rules, then a scheduled BGSAVE.
    pub fn persist_cron(&mut self, now_ms: i64) {
        let now_s = now_ms / 1000;
        if self.persist.child.is_none() && self.persist.aof_rewrite_scheduled {
            self.aof_rewrite(now_ms);
            return;
        }
        if let Some(c) = &self.persist.child {
            if c.end_ms <= now_ms
                && let Some(c) = self.persist.child.take()
            {
                match c.kind {
                    _ if c.killed => {}
                    ChildKind::Rdb => {
                        self.dirty_mark += c.dirty_before.min(self.dirty());
                        self.lastsave = now_s;
                        self.persist.rdb_last_time = now_s - c.start;
                    }
                    ChildKind::Aof => {
                        self.persist.aof_last_time = now_s - c.start;
                        if self.persist.aof == AofState::WaitRewrite {
                            self.persist.aof = AofState::On;
                        }
                    }
                }
            }
        } else if self.cfg.save.iter().any(|&(secs, changes)| self.dirty() >= changes as u64 && now_s - self.lastsave > secs) {
            self.fork(ChildKind::Rdb, now_ms);
        }
        if self.persist.child.is_none() && self.persist.bgsave_scheduled {
            self.persist.bgsave_scheduled = false;
            self.fork(ChildKind::Rdb, now_ms);
        }
    }

    /// CONFIG SET appendonly (`updateAppendonly`): start or stop the AOF when its state differs.
    pub fn set_appendonly(&mut self, on: bool, now_ms: i64, in_exec: bool) {
        if !on && self.persist.aof != AofState::Off {
            self.stop_append_only();
        } else if on && self.persist.aof == AofState::Off {
            self.start_append_only(now_ms, in_exec);
        }
    }

    /// The AOF at startup with `appendonly yes`.
    pub fn open_aof_at_start(&mut self) {
        self.persist.aof = AofState::On;
    }
}

/// SAVE
pub fn save(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    if cx.eng.persist.in_progress(ChildKind::Rdb) {
        return Err(Error::new("ERR Background save already in progress"));
    }
    cx.eng.stats.rdb_saves += 1;
    cx.eng.reset_dirty();
    cx.eng.lastsave = cx.now / 1000;
    Ok(Reply::Ok)
}

/// BGSAVE [SCHEDULE | CANCEL]
pub fn bgsave(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let exec = cx.mode == Mode::Exec;
    let now = cx.now;
    let p = &mut cx.eng.persist;
    let mut schedule = false;
    for a in &args[1..] {
        if eq(a, "schedule") {
            schedule = true;
        } else if !eq(a, "cancel") {
            return Err(SYNTAX);
        } else if args.len() != 2 {
            return Err(Error::new("ERR Cancel cannot be combined with other options"));
        } else if p.in_progress(ChildKind::Rdb) {
            p.kill_rdb(now);
            return Ok(Reply::status("Background saving cancelled"));
        } else if p.bgsave_scheduled {
            p.bgsave_scheduled = false;
            return Ok(Reply::status("Scheduled background saving cancelled"));
        } else {
            return Err(Error::new("ERR Background saving is currently not in progress or scheduled"));
        }
    }
    if p.in_progress(ChildKind::Rdb) {
        Err(Error::new("ERR Background save already in progress"))
    } else if p.child.is_some() || exec {
        if schedule || exec {
            p.bgsave_scheduled = true;
            Ok(Reply::status("Background saving scheduled"))
        } else {
            Err(Error::new(
                "ERR Another child process is active (AOF?): can't BGSAVE right now. Use BGSAVE SCHEDULE in order to schedule a BGSAVE whenever possible.",
            ))
        }
    } else {
        cx.eng.fork(ChildKind::Rdb, cx.now);
        Ok(Reply::status("Background saving started"))
    }
}

/// BGREWRITEAOF
pub fn bgrewriteaof(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    let exec = cx.mode == Mode::Exec;
    let p = &mut cx.eng.persist;
    if p.in_progress(ChildKind::Aof) {
        Err(Error::new("ERR Background append only file rewriting already in progress"))
    } else if p.child.is_some() || exec {
        p.aof_rewrite_scheduled = true;
        Ok(Reply::status("Background append only file rewriting scheduled"))
    } else if cx.eng.aof_rewrite(cx.now) {
        Ok(Reply::status("Background append only file rewriting started"))
    } else {
        Err(Error::new("ERR Can't execute an AOF background rewriting. Please check the server logs for more information."))
    }
}
