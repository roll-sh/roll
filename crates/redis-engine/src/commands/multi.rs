//! Transactions: MULTI, EXEC, DISCARD, WATCH, UNWATCH.

use super::*;
use crate::value::ValueRef;
use crate::client::Multi;
use crate::cmd;
use crate::engine::{Effect, Mode};

pub static COMMANDS: &[Command] = &[
    cmd!("multi", 1, NOSCRIPT | LOADING | STALE | FAST | NO_MULTI | ALLOW_BUSY | TXN_CONTROL, 0, 0, 0, multi, Transactions),
    cmd!("exec", -1, NOSCRIPT | LOADING | STALE | NO_MANDATORY_KEYS | TXN_CONTROL, keys = exec_keys, exec, Transactions),
    cmd!("discard", 1, NOSCRIPT | LOADING | STALE | FAST | ALLOW_BUSY | TXN_CONTROL, 0, 0, 0, discard, Transactions),
    cmd!("watch", -2, NOSCRIPT | LOADING | STALE | FAST | NO_MULTI | ALLOW_BUSY | TXN_CONTROL, 1, -1, 1, watch, Transactions),
    cmd!("unwatch", 1, NOSCRIPT | LOADING | STALE | FAST | ALLOW_BUSY, 0, 0, 0, unwatch, Transactions),
];

pub fn multi(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    cx.client.used_multi = true;
    cx.client.multi = Some(Multi { db: cx.client.db, ..Multi::default() });
    Ok(Reply::Ok)
}

pub fn discard(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    if cx.client.multi.take().is_none() {
        return Err(Error::new("ERR DISCARD without MULTI"));
    }
    let id = cx.client.id;
    cx.eng.unwatch_all(id);
    Ok(Reply::Ok)
}

pub fn watch(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let now = cx.now;
    cx.client.used_multi = true;
    for k in &args[1..] {
        cx.eng.watch(cx.client, k, now);
    }
    Ok(Reply::Ok)
}

pub fn unwatch(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    let id = cx.client.id;
    cx.eng.unwatch_all(id);
    Ok(Reply::Ok)
}

/// A condition of EXEC on a key.
enum ExecCond<'a> {
    IfEq(&'a Bytes),
    IfNe(&'a Bytes),
    Nx,
    Xx,
}

/// `[IFEQ key value | IFNE key value | NX key | XX key] …`: each condition with its key's place.
fn exec_conditions(args: &[Bytes]) -> Option<Vec<(usize, ExecCond<'_>)>> {
    let mut out = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let key = i + 1;
        let (cond, words) = match args[i].to_ascii_lowercase().as_slice() {
            b"ifeq" => (ExecCond::IfEq(args.get(i + 2)?), 3),
            b"ifne" => (ExecCond::IfNe(args.get(i + 2)?), 3),
            b"nx" => (ExecCond::Nx, 2),
            b"xx" => (ExecCond::Xx, 2),
            _ => return None,
        };
        args.get(key)?;
        out.push((key, cond));
        i += words;
    }
    Some(out)
}

pub(super) fn exec_keys(args: &[Bytes]) -> Vec<usize> {
    exec_conditions(args).unwrap_or_default().into_iter().map(|(key, _)| key).collect()
}

/// `checkExecConditions`: whether every condition holds; the syntax of all of them is checked
/// before any key is read.
fn exec_conditions_hold(cx: &mut Cx, args: &[Bytes]) -> Result<bool, &'static str> {
    for (key, cond) in exec_conditions(args).ok_or("invalid check condition syntax")? {
        let found = cx.peek(&args[key]).map(|e| e.value());
        let equals = |v: &Bytes| match &found {
            None => Ok(false),
            Some(ValueRef::Str(s)) => Ok(*s == &v[..]),
            Some(_) => Err("WRONGTYPE Operation against a key holding the wrong kind of value"),
        };
        let holds = match cond {
            ExecCond::IfEq(v) => equals(v)?,
            ExecCond::IfNe(v) => !equals(v)?,
            ExecCond::Nx => found.is_none(),
            ExecCond::Xx => found.is_some(),
        };
        if !holds {
            return Ok(false);
        }
    }
    Ok(true)
}

/// EXEC [IFEQ key value | IFNE key value | NX key | XX key …]
pub fn exec(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let Some(m) = cx.client.multi.take() else {
        return Err(Error::new("ERR EXEC without MULTI"));
    };
    let id = cx.client.id;
    cx.no_propagate();
    if m.error {
        cx.eng.unwatch_all(id);
        return Err(Error::new("EXECABORT Transaction discarded because of previous errors."));
    }
    let failed = cx.eng.watch_failed(id, cx.now);
    cx.eng.unwatch_all(id);
    if failed {
        return Ok(Reply::NilArray);
    }
    match exec_conditions_hold(cx, args) {
        Ok(true) => {}
        Ok(false) => return Ok(Reply::NilArray),
        Err(why) => return Err(Error::msg(format!("EXECABORT Transaction discarded because of: {why}"))),
    }
    let start = cx.eng.effects.len();
    let mut replies = Vec::with_capacity(m.queued.len());
    cx.eng.exec_out_bytes = format!("*{}\r\n", m.queued.len()).len() as u64;
    cx.client.executing = Some((m.queued.len() as i64, m.argument_memory()));
    // A debugging session ending inside the transaction closes the client after its reply:
    // the rest still runs, but its replies are dropped (a forked session's child has only the
    // ones before it).
    let mut cut = None;
    for args in &m.queued {
        let actions = cx.eng.server_actions.len();
        let r = cx.call(args, Mode::Exec);
        if cut.is_some() {
            continue;
        }
        if let Some(crate::commands::replication::ServerAction::LdbFork { prefix, .. }) = cx.eng.server_actions.get_mut(actions) {
            *prefix = partial_exec_reply(m.queued.len(), &replies, cx.client.resp);
            cut = Some(replies.len());
        }
        replies.push(r);
        if cut.is_none() && cx.client.ldb_ended {
            cut = Some(replies.len());
        }
    }
    cx.client.executing = None;
    wrap_effects(cx, start);
    match cut {
        Some(n) => Ok(Reply::Raw(partial_exec_reply(m.queued.len(), &replies[..n], cx.client.resp))),
        None => Ok(Reply::Array(replies)),
    }
}

/// EXEC's reply as far as it got: the full count, then the replies there are.
fn partial_exec_reply(count: usize, replies: &[Reply], resp: u8) -> Bytes {
    let mut out = bytes::BytesMut::from(format!("*{count}\r\n").as_bytes());
    for r in replies {
        r.encode(resp, &mut out);
    }
    out.freeze()
}

/// Wrap the effects produced since `start` in MULTI/EXEC so replicas apply them atomically.
pub fn wrap_effects(cx: &mut Cx, start: usize) {
    let n = cx.eng.effects.len() - start;
    if n > 1 {
        let db = cx.eng.effects[start].db;
        cx.eng.effects.insert(start, Effect { db, args: vec![Bytes::from_static(b"MULTI")] });
        cx.eng.effects.push(Effect { db, args: vec![Bytes::from_static(b"EXEC")] });
        cx.eng.written.moved(start);
    }
}

#[cfg(test)]
mod tests {
    use crate::client::Client;
    use crate::{Engine, Outcome, Reply};
    use bytes::Bytes;

    fn run(eng: &mut Engine, c: &mut Client, line: &str) -> Reply {
        let args: Vec<Bytes> = line.split(' ').map(|s| Bytes::copy_from_slice(s.as_bytes())).collect();
        match eng.call(c, &args) {
            Outcome::Reply(r) => r,
            Outcome::Blocked => panic!("blocked"),
        }
    }

    /// A key stored already expired, watched, then removed: logically unchanged, EXEC runs
    /// (touchWatchedKey's `wk->expired`).
    #[test]
    fn watched_expired_key_deleted_later() {
        let mut eng = Engine::standalone();
        let mut c = Client::new(1);
        assert_eq!(run(&mut eng, &mut c, "MSETEX 1 w 1e3 EXAT 1"), Reply::Int(1));
        assert_eq!(run(&mut eng, &mut c, "WATCH w"), Reply::Ok);
        eng.active_expire(1_000_000);
        assert_eq!(run(&mut eng, &mut c, "MULTI"), Reply::Ok);
        assert_eq!(run(&mut eng, &mut c, "EXEC"), Reply::Array(vec![]));
        // Without the cycle in between too.
        assert_eq!(run(&mut eng, &mut c, "MSETEX 1 w 1e3 EXAT 1"), Reply::Int(1));
        assert_eq!(run(&mut eng, &mut c, "WATCH w"), Reply::Ok);
        assert_eq!(run(&mut eng, &mut c, "MULTI"), Reply::Ok);
        assert_eq!(run(&mut eng, &mut c, "EXEC"), Reply::Array(vec![]));
    }
}
