//! CLIENT: connection introspection and control (LIST, INFO, KILL, PAUSE, UNBLOCK…) and
//! client-side caching (TRACKING, CACHING, GETREDIR, TRACKINGINFO), as in Valkey's networking.c.

use super::client_filter::ClientFilter;
use super::*;
use crate::client::ReplyMode;
use crate::clients::View;
use crate::cmd;
use crate::Engine;
use crate::clients::Track;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Seconds without input after which a connection drops its (empty) buffers.
const TRIM_IDLE_SECS: i64 = 2;

pub static CLIENT: &[Command] = &[
    cmd!("id", 2, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, id, Connection),
    cmd!("getname", 2, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, getname, Connection),
    cmd!("setname", 3, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, setname, Connection),
    cmd!("setinfo", 4, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, setinfo, Connection),
    cmd!("info", 2, NOSCRIPT | LOADING | STALE, 0, 0, 0, info, Connection),
    cmd!("list", -2, ADMIN | NOSCRIPT | LOADING | STALE, 0, 0, 0, list, Connection),
    cmd!("kill", -3, ADMIN | NOSCRIPT | LOADING | STALE, 0, 0, 0, kill, Connection),
    cmd!("pause", -3, ADMIN | NOSCRIPT | LOADING | STALE, 0, 0, 0, pause, Connection),
    cmd!("unpause", 2, ADMIN | NOSCRIPT | LOADING | STALE, 0, 0, 0, unpause, Connection),
    cmd!("unblock", -3, ADMIN | NOSCRIPT | LOADING | STALE, 0, 0, 0, unblock, Connection),
    cmd!("reply", 3, NOSCRIPT | LOADING | STALE | NO_MULTI | ALLOW_BUSY, 0, 0, 0, reply, Connection),
    cmd!("no-evict", 3, ADMIN | NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, no_evict, Connection),
    cmd!("no-touch", 3, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, no_touch, Connection),
    cmd!("tracking", -3, NOSCRIPT | LOADING | STALE, 0, 0, 0, tracking, Connection),
    cmd!("trackinginfo", 2, NOSCRIPT | LOADING | STALE, 0, 0, 0, trackinginfo, Connection),
    cmd!("caching", 3, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, caching, Connection),
    cmd!("capa", -3, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, capa, Connection),
    cmd!("import-source", 3, NOSCRIPT | LOADING | STALE, 0, 0, 0, import_source, Connection),
    cmd!("getredir", 2, NOSCRIPT | LOADING | STALE | ALLOW_BUSY, 0, 0, 0, getredir, Connection),
    cmd!("help", 2, LOADING | STALE, 0, 0, 0, client_help, Connection),
];

fn id(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    Ok(Reply::Int(cx.client.id as i64))
}

fn getname(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    Ok(cx.client.name.clone().map_or(Reply::Nil, Reply::Bulk))
}

/// `validateClientName`.
pub fn validate_name(n: &[u8]) -> Result<(), Error> {
    if n.iter().any(|&c| !(b'!'..=b'~').contains(&c)) {
        return Err(Error::new("ERR Client names cannot contain spaces, newlines or special characters."));
    }
    Ok(())
}

fn setname(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    validate_name(&args[2])?;
    cx.client.name = if args[2].is_empty() { None } else { Some(args[2].clone()) };
    Ok(Reply::Ok)
}

fn setinfo(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let v = &args[3];
    let lib_name = eq(&args[2], "lib-name");
    if !lib_name && !eq(&args[2], "lib-ver") {
        return Err(Error::msg(format!("ERR Unrecognized option '{}'", redis_proto::escape(&args[2]))));
    }
    if v.iter().any(|&c| !(b'!'..=b'~').contains(&c)) {
        return Err(Error::msg(format!(
            "ERR {} cannot contain spaces, newlines or special characters.",
            String::from_utf8_lossy(&args[2]).to_lowercase()
        )));
    }
    let v: Option<Arc<str>> = if v.is_empty() { None } else { Some(String::from_utf8_lossy(v).into()) };
    if lib_name {
        cx.client.lib_name = v;
    } else {
        cx.client.lib_ver = v;
    }
    Ok(Reply::Ok)
}

fn info(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let line = line_for_current(cx, args);
    Ok(Reply::Verbatim("txt", Bytes::from(line + "\n")))
}

fn line_for_current(cx: &Cx, args: &[Bytes]) -> String {
    let view = View::of(cx.client);
    let stats = cx.client.conn.clone();
    line(cx.eng, cx.client.id, &view, stats.as_deref(), Some(args), cx.now)
}

/// `getClientType`: 0 normal, 1 replica, 2 pubsub, 3 master.
pub fn client_type(view: &View, stats: Option<&crate::client::ConnStats>) -> u8 {
    if !view.monitor && stats.is_some_and(|s| s.replica.load(Ordering::Relaxed)) {
        1
    } else if view.subscriptions() > 0 {
        2
    } else {
        0
    }
}

/// What the engine knows about a client beyond its [`View`].
#[derive(Default)]
pub struct Derived<'a> {
    pub track: Option<&'a Track>,
    pub blocked: bool,
    pub dirty_cas: bool,
    pub watch: usize,
}

impl<'a> Derived<'a> {
    pub fn of(eng: &'a Engine, id: u64) -> Self {
        Self {
            track: eng.clients.track(id),
            blocked: eng.is_blocked(id),
            dirty_cas: eng.watches.dirty.contains(&id),
            watch: eng.watches.by_client.get(&id).map_or(0, |l| l.len()),
        }
    }
}

/// A client's memory as Valkey accounts it (`getClientMemoryUsage`).
pub struct Mem {
    pub qbuf: u64,
    pub qbuf_free: u64,
    pub argv_mem: u64,
    pub total: u64,
}

/// `getClientMemoryUsage`: the query buffer (Valkey's shared 16KB one while a command runs from
/// it), the client struct, the static reply buffer, argv, MULTI state, watched keys, pub/sub
/// and tracking prefix dictionaries, and the reply list.
pub fn mem(v: &View, d: &Derived, stats: Option<&crate::client::ConnStats>, current: Option<&[Bytes]>) -> Mem {
    const CLIENT_STRUCT: u64 = 640;
    let load = |f: fn(&crate::client::ConnStats) -> u64| stats.map_or(0, f);
    let unparsed = load(|s| s.qbuf.load(Ordering::Relaxed));
    let parsed = load(|s| s.pending_input.load(Ordering::Relaxed));
    // The command being run, parsed into argv (a connection counts it among its parsed input).
    let (cur_qbuf, argv_mem, argc) = current.map_or((0, 0, 0), |a| {
        (redis_proto::command_len(a) as u64, a.iter().map(|x| x.len() as u64).sum::<u64>(), a.len() as u64)
    });
    // The arguments of a command still being read have left the query buffer for argv.
    let argv_mem = argv_mem + load(|s| s.partial_argv.load(Ordering::Relaxed));
    // A command that used the buffer up has left it empty; one with more behind it hasn't yet.
    let qbuf = if unparsed == 0 && parsed <= cur_qbuf { 0 } else { unparsed + parsed.max(cur_qbuf) };
    // The query buffer while there's input or the client keeps its own (see `qbuf_owned`).
    let owned = load(|s| u64::from(s.qbuf_owned.load(Ordering::Relaxed))) == 1;
    let (qbuf_free, qbuf_alloc) = if qbuf == 0 && !owned {
        (0, 0)
    } else {
        // PROTO_IOBUF_LEN at least, for the shared buffer a running command is read from.
        let cap = load(|s| s.qbuf_cap.load(Ordering::Relaxed));
        crate::client::sds_room(qbuf, if owned { cap } else { cap.max(16 * 1024) })
    };
    let multi = if v.multi >= 0 {
        // `multiStateMemOverhead`: the arguments and room for the queued commands.
        const MULTI_CMD: u64 = 40;
        let count = v.multi as u64;
        v.multi_mem as u64 + if count == 0 { 0 } else { count.next_power_of_two().max(2) * MULTI_CMD }
    } else {
        0
    };
    let dict = |n: usize| if n == 0 { 0 } else { n as u64 * 24 + (n.max(4).next_power_of_two() as u64) * 8 };
    let pubsub = dict(v.sub) + dict(v.psub) + dict(v.ssub);
    let prefixes = d.track.map_or(0, |t| if t.prefixes.is_empty() { 0 } else { (t.prefixes.len() as u64 + 1) * 32 });
    let omem = load(|s| s.obuf.load(Ordering::Relaxed));
    let total = qbuf_alloc
        + CLIENT_STRUCT
        + stats.map_or(crate::client::REPLY_CHUNK as u64, |s| s.reply_buffer_size())
        + argv_mem
        + 8 * argc
        + multi
        + d.watch as u64 * 80
        + pubsub
        + prefixes
        + omem;
    Mem { qbuf, qbuf_free, argv_mem, total }
}

/// The CLIENT LIST / CLIENT INFO line of a registered client.
pub fn line(eng: &Engine, id: u64, v: &View, stats: Option<&crate::client::ConnStats>, current: Option<&[Bytes]>, now: i64) -> String {
    line_with(id, v, &Derived::of(eng, id), stats, current, now)
}

/// The `flags=` letters of a client.
pub fn flags(v: &View, d: &Derived, stats: Option<&crate::client::ConnStats>) -> String {
    let track = d.track;
    let blocked = d.blocked || stats.is_some_and(|s| s.postponed.load(Ordering::Relaxed));
    let mut flags = String::new();
    if v.monitor {
        flags.push('O');
    } else if stats.is_some_and(|s| s.replica.load(Ordering::Relaxed)) {
        flags.push('S');
    }
    if v.subscriptions() > 0 {
        flags.push('P');
    }
    if v.in_multi {
        flags.push('x');
    }
    if blocked {
        flags.push('b');
    }
    if let Some(t) = track {
        flags.push('t');
        if t.broken {
            flags.push('R');
        }
        if t.bcast {
            flags.push('B');
        }
    }
    if d.dirty_cas {
        flags.push('d');
    }
    if stats.is_some_and(|s| s.killed.load(Ordering::Relaxed)) {
        flags.push('c');
    }
    if v.readonly {
        flags.push('r');
    }
    if v.no_evict {
        flags.push('e');
    }
    if v.no_touch {
        flags.push('T');
    }
    if v.import_source {
        flags.push('I');
    }
    if flags.is_empty() {
        flags.push('N');
    }
    flags
}

/// The CLIENT LIST / CLIENT INFO line (`catClientInfoString`). `current` carries the
/// arguments of the command being run when this is the calling client.
pub fn line_with(id: u64, v: &View, d: &Derived, stats: Option<&crate::client::ConnStats>, current: Option<&[Bytes]>, now: i64) -> String {
    let flags = flags(v, d, stats);
    let capa = if v.capa_redirect { "r" } else { "" };
    let load = |f: fn(&crate::client::ConnStats) -> u64| stats.map_or(0, f);
    let Mem { qbuf, qbuf_free, argv_mem, total: tot_mem } = mem(v, d, stats, current);
    let omem = load(|s| s.obuf.load(Ordering::Relaxed));
    let (obl, oll) = (load(|s| s.obl.load(Ordering::Relaxed)), load(|s| s.oll.load(Ordering::Relaxed)));
    let rbs = stats.map_or(crate::client::REPLY_CHUNK as u64, |s| s.reply_buffer_size());
    // Until the cron first sees it, a client's peak is its whole buffer.
    let rbp = stats.map_or(rbs, |s| if s.rbs.load(Ordering::Relaxed) == 0 { rbs } else { s.rbp.load(Ordering::Relaxed) });
    let idle = if current.is_some() {
        0
    } else {
        stats.map_or(0, |s| (now / 1000 - s.last_interaction.load(Ordering::Relaxed)).max(0))
    };
    let fd = stats.map_or(-1, |s| s.fd.load(Ordering::Relaxed));
    let watch = d.watch;
    let redir = d.track.map_or(-1, |t| t.redirect as i64);
    format!(
        "id={id} addr={} laddr={} fd={fd} name={} age={} idle={idle} flags={flags} capa={capa} db={} sub={} psub={} ssub={} multi={} watch={watch} qbuf={qbuf} qbuf-free={qbuf_free} argv-mem={argv_mem} multi-mem={} rbs={rbs} rbp={rbp} obl={obl} oll={oll} omem={omem} tot-mem={tot_mem} events=r cmd={} user={} redir={redir} resp={} lib-name={} lib-ver={} tot-net-in={} tot-net-out={} tot-cmds={}",
        v.addr,
        v.laddr,
        v.name.as_ref().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default(),
        now / 1000 - v.created_ms / 1000,
        v.db,
        v.sub,
        v.psub,
        v.ssub,
        v.multi,
        v.multi_mem,
        v.last_cmd,
        v.user.name,
        v.resp,
        v.lib_name.as_deref().unwrap_or(""),
        v.lib_ver.as_deref().unwrap_or(""),
        load(|s| s.net_in.load(Ordering::Relaxed)),
        load(|s| s.net_out.load(Ordering::Relaxed)),
        load(|s| s.cmds.load(Ordering::Relaxed)),
    )
}

/// The clients a filter matches, in id order (the caller's own as it is now).
fn matching(cx: &Cx, filter: &ClientFilter) -> Vec<u64> {
    let me = cx.client.id;
    let mut ids: Vec<u64> = cx.eng.clients.ids.iter().copied().collect();
    if !ids.contains(&me) {
        ids.push(me);
        ids.sort_unstable();
    }
    ids.retain(|&id| {
        let d = Derived::of(cx.eng, id);
        if id == me {
            return filter.matches(id, &View::of(cx.client), &d, cx.client.conn.as_deref(), true, cx.now);
        }
        let e = &cx.eng.clients.by_id[&id];
        filter.matches(id, &e.view, &d, Some(&e.stats), false, cx.now)
    });
    ids
}

fn list(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    if args.len() == 3 {
        return Err(SYNTAX);
    }
    let filter = ClientFilter::parse(cx, &args[2..], false)?;
    let mut out = String::new();
    for id in matching(cx, &filter) {
        if id == cx.client.id {
            out.push_str(&line_for_current(cx, args));
        } else {
            let e = &cx.eng.clients.by_id[&id];
            out.push_str(&line(cx.eng, id, &e.view, Some(&e.stats), None, cx.now));
        }
        out.push('\n');
    }
    Ok(Reply::Verbatim("txt", Bytes::from(out)))
}

fn kill(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let filter = if args.len() == 3 { ClientFilter::addr(&args[2]) } else { ClientFilter::parse(cx, &args[2..], true)? };
    let killed = matching(cx, &filter);
    for id in &killed {
        if *id == cx.client.id {
            // Closed after this reply.
            if let Some(s) = &cx.client.conn {
                s.killed.store(true, Ordering::Relaxed);
            }
        } else {
            let e = &cx.eng.clients.by_id[id];
            e.stats.killed.store(true, Ordering::Relaxed);
            if let Some(sink) = &e.sink {
                sink.kill();
            }
        }
    }
    if args.len() == 3 {
        return if killed.is_empty() { Err(Error::new("ERR No such client")) } else { Ok(Reply::Ok) };
    }
    Ok(Reply::Int(killed.len() as i64))
}

fn capa(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    // Unknown capabilities are ignored, so clients can claim ones a server doesn't know.
    cx.client.capa_redirect |= args[2..].iter().any(|a| eq(a, "redirect"));
    Ok(Reply::Ok)
}

fn import_source(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    if !cx.cfg().import_mode && !eq(&args[2], "off") {
        return Err(Error::new("ERR Server is not in import mode"));
    }
    cx.client.import_source = on_off(&args[2])?;
    Ok(Reply::Ok)
}

fn unblock(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let mut error = false;
    if args.len() == 4 {
        if eq(&args[3], "timeout") {
            error = false;
        } else if eq(&args[3], "error") {
            error = true;
        } else {
            return Err(Error::new("ERR CLIENT UNBLOCK reason should be TIMEOUT or ERROR"));
        }
    }
    let target = int(&args[2])? as u64;
    let Some(sink) = cx.eng.blocking.waiters.get(&target).and_then(|w| w.client.sink.clone()) else { return Ok(Reply::Int(0)) };
    let resp = cx.eng.blocking.waiters[&target].client.resp;
    match cx.eng.unblock(target, error) {
        Some(r) => {
            sink.unblock(r.to_bytes(resp), false);
            Ok(Reply::Int(1))
        }
        None => Ok(Reply::Int(0)),
    }
}

fn pause(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let mut all = true;
    if args.len() == 4 {
        if eq(&args[3], "write") {
            all = false;
        } else if !eq(&args[3], "all") {
            return Err(Error::new("ERR CLIENT PAUSE mode must be WRITE or ALL"));
        }
    }
    let t = crate::util::parse_i64(&args[2]).ok_or(Error::new("ERR timeout is not an integer or out of range"))?;
    if t < 0 {
        return Err(Error::new("ERR timeout is negative"));
    }
    let end = if t > 0 { cx.now + t } else { 0 };
    let old = cx.eng.clients.pause.map_or(0, |(e, _)| e);
    cx.eng.clients.pause = Some((old.max(end), all));
    Ok(Reply::Ok)
}

fn unpause(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    cx.eng.clients.pause = None;
    Ok(Reply::Ok)
}

fn reply(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let mode = if eq(&args[2], "on") {
        ReplyMode::On
    } else if eq(&args[2], "off") {
        ReplyMode::Off
    } else if eq(&args[2], "skip") {
        // SKIP while OFF keeps it off.
        if cx.client.reply_mode == ReplyMode::Off { ReplyMode::Off } else { ReplyMode::Skip }
    } else {
        return Err(SYNTAX);
    };
    cx.client.reply_mode = mode;
    Ok(Reply::Ok)
}

fn on_off(a: &[u8]) -> Result<bool, Error> {
    if eq(a, "on") {
        Ok(true)
    } else if eq(a, "off") {
        Ok(false)
    } else {
        Err(SYNTAX)
    }
}

fn no_evict(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    cx.client.no_evict = on_off(&args[2])?;
    Ok(Reply::Ok)
}

fn no_touch(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    cx.client.no_touch = on_off(&args[2])?;
    Ok(Reply::Ok)
}

fn tracking(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let (mut redirect, mut bcast, mut optin, mut optout, mut noloop) = (0i64, false, false, false, false);
    let mut prefixes: Vec<Bytes> = Vec::new();
    let mut j = 3;
    while j < args.len() {
        let more = j + 1 < args.len();
        let a = &args[j];
        if eq(a, "redirect") && more {
            j += 1;
            if redirect != 0 {
                return Err(Error::new("ERR A client can only redirect to a single other client"));
            }
            redirect = int(&args[j])?;
            if redirect as u64 != cx.client.id && !cx.eng.clients.by_id.contains_key(&(redirect as u64)) {
                return Err(Error::new("ERR The client ID you want redirect to does not exist"));
            }
        } else if eq(a, "bcast") {
            bcast = true;
        } else if eq(a, "optin") {
            optin = true;
        } else if eq(a, "optout") {
            optout = true;
        } else if eq(a, "noloop") {
            noloop = true;
        } else if eq(a, "prefix") && more {
            j += 1;
            prefixes.push(args[j].clone());
        } else {
            return Err(SYNTAX);
        }
        j += 1;
    }
    let id = cx.client.id;
    if eq(&args[2], "on") {
        if !bcast && !prefixes.is_empty() {
            return Err(Error::new("ERR PREFIX option requires BCAST mode to be enabled"));
        }
        if let Some(t) = cx.eng.clients.track(id)
            && t.bcast != bcast
        {
            return Err(Error::new(
                "ERR You can't switch BCAST mode on/off before disabling tracking for this client, and then re-enabling it with a different mode.",
            ));
        }
        if bcast && (optin || optout) {
            return Err(Error::new("ERR OPTIN and OPTOUT are not compatible with BCAST"));
        }
        if optin && optout {
            return Err(Error::new("ERR You can't specify both OPTIN mode and OPTOUT mode"));
        }
        if let Some(t) = cx.eng.clients.track(id)
            && ((optin && t.optout) || (optout && t.optin))
        {
            return Err(Error::new(
                "ERR You can't switch OPTIN/OPTOUT mode before disabling tracking for this client, and then re-enabling it with a different mode.",
            ));
        }
        if bcast && let Some(e) = cx.eng.clients.prefix_collision(id, &prefixes) {
            return Err(Error::msg(e));
        }
        if !cx.eng.clients.by_id.contains_key(&id) {
            // Not a registered connection (embedded use): track it anyway.
            let mut c = cx.client.clone();
            c.conn.get_or_insert_with(Default::default);
            cx.eng.clients.register(&c);
        }
        let opts = crate::clients::Track { bcast, optin, optout, noloop, redirect: redirect as u64, prefixes: prefixes.into_iter().collect(), ..Default::default() };
        cx.eng.clients.enable_tracking(id, opts);
    } else if eq(&args[2], "off") {
        cx.eng.clients.disable_tracking(id);
    } else {
        return Err(SYNTAX);
    }
    Ok(Reply::Ok)
}

fn caching(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let id = cx.client.id;
    let Some(t) = cx.eng.clients.track_mut(id) else {
        return Err(Error::new("ERR CLIENT CACHING can be called only when the client is in tracking mode with OPTIN or OPTOUT mode enabled"));
    };
    if eq(&args[2], "yes") {
        if !t.optin {
            return Err(Error::new("ERR CLIENT CACHING YES is only valid when tracking is enabled in OPTIN mode."));
        }
    } else if eq(&args[2], "no") {
        if !t.optout {
            return Err(Error::new("ERR CLIENT CACHING NO is only valid when tracking is enabled in OPTOUT mode."));
        }
    } else {
        return Err(SYNTAX);
    }
    t.caching = true;
    Ok(Reply::Ok)
}

fn getredir(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    Ok(Reply::Int(cx.eng.clients.track(cx.client.id).map_or(-1, |t| t.redirect as i64)))
}

fn trackinginfo(cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    let t = cx.eng.clients.track(cx.client.id);
    let mut flags = vec![Reply::bulk(if t.is_some() { "on" } else { "off" })];
    if let Some(t) = t {
        if t.bcast {
            flags.push(Reply::bulk("bcast"));
        }
        if t.optin {
            flags.push(Reply::bulk("optin"));
            if t.caching {
                flags.push(Reply::bulk("caching-yes"));
            }
        }
        if t.optout {
            flags.push(Reply::bulk("optout"));
            if t.caching {
                flags.push(Reply::bulk("caching-no"));
            }
        }
        if t.noloop {
            flags.push(Reply::bulk("noloop"));
        }
        if t.broken {
            flags.push(Reply::bulk("broken_redirect"));
        }
    }
    Ok(Reply::Map(vec![
        (Reply::bulk("flags"), Reply::Set(flags)),
        (Reply::bulk("redirect"), Reply::Int(t.map_or(-1, |t| t.redirect as i64))),
        (Reply::bulk("prefixes"), Reply::Array(t.map_or(Vec::new(), |t| t.prefixes.iter().cloned().map(Reply::Bulk).collect()))),
    ]))
}

fn client_help(_cx: &mut Cx, _args: &[Bytes]) -> CmdResult {
    Ok(help(&[
        "CLIENT <subcommand> [<arg> [value] [opt] ...]. Subcommands are:",
        "CACHING (YES|NO)",
        "    Enable/disable tracking of the keys for next command in OPTIN/OPTOUT modes.",
        "CAPA <option> [options...]",
        "    The client claims its some capability options. Options are:",
        "    * REDIRECT",
        "      The client can handle redirection (standalone failover and keyless commands on replicas).",
        "GETREDIR",
        "    Return the client ID we are redirecting to when tracking is enabled.",
        "GETNAME",
        "    Return the name of the current connection.",
        "ID",
        "    Return the ID of the current connection.",
        "INFO",
        "    Return information about the current client connection.",
        "KILL <ip:port>",
        "    Kill connection made from <ip:port>.",
        "KILL <option> <value> [<option> <value> [...]]",
        "    Kill connections. Options are:",
        "    * ADDR (<ip:port>|<unixsocket>:0)",
        "      Kill connections made from the specified address.",
        "    * LADDR (<ip:port>|<unixsocket>:0)",
        "      Kill connections made to the specified local address.",
        "    * TYPE (NORMAL|PRIMARY|REPLICA|PUBSUB)",
        "      Kill connections by type.",
        "    * USER <username>",
        "      Kill connections authenticated by <username>.",
        "    * SKIPME (YES|NO)",
        "      Skip killing current connection (default: yes).",
        "    * ID <client-id> [<client-id>...]",
        "      Kill connections by client IDs.",
        "    * MAXAGE <maxage>",
        "      Kill connections older than the specified age.",
        "    * FLAGS <flags>",
        "      Kill connections that include the specified flags.",
        "    * NAME <client-name>",
        "      Kill connections with the specified name.",
        "    * IDLE <idle>",
        "      Kill connections with idle time greater than or equal to <idle> seconds.",
        "    * LIB-NAME <library-name>",
        "      Kill connections with the specified library name.",
        "    * LIB-VER <library-version>",
        "      Kill connections with the specified library version.",
        "    * DB <db-id>",
        "      Kill connections currently operating on the specified database ID.",
        "    * CAPA <capa>",
        "      Kill connections currently with the specified capa.",
        "    * IP <ip>",
        "      Kill connections made from the specified ip.",
        "LIST [options ...]",
        "    Return information about client connections. Options:",
        "    * TYPE (NORMAL|PRIMARY|REPLICA|PUBSUB)",
        "      Return clients of specified type.",
        "    * USER <username>",
        "      Return clients authenticated by <username>.",
        "    * ADDR <ip:port>",
        "      Return clients connected from the specified address.",
        "    * LADDR <ip:port>",
        "      Return clients connected to the specified local address.",
        "    * ID <client-id> [<client-id>...]",
        "      Return clients with the specified IDs.",
        "    * SKIPME (YES|NO)",
        "      Exclude the current client from the list (default: no).",
        "    * MAXAGE <maxage>",
        "      List connections older than the specified age.",
        "    * FLAGS <flags>",
        "      Return clients with the specified flags.",
        "    * NAME <client-name>",
        "      Return clients with the specified name.",
        "    * IDLE <idle>",
        "      Return clients with idle time greater than or equal to <idle> seconds.",
        "    * LIB-NAME <lib-name>",
        "      Return clients with the specified lib name.",
        "    * LIB-VER <lib-version>",
        "      Return clients with the specified lib version.",
        "    * DB <db-id>",
        "      Return clients currently operating on the specified database ID.",
        "    * CAPA <capa>",
        "      Return connections currently with the specified capa.",
        "    * IP <ip>",
        "      Return connections made from the specified ip.",
        "UNPAUSE",
        "    Stop the current client pause, resuming traffic.",
        "PAUSE <timeout> [WRITE|ALL]",
        "    Suspend all, or just write, clients for <timeout> milliseconds.",
        "REPLY (ON|OFF|SKIP)",
        "    Control the replies sent to the current connection.",
        "SETNAME <name>",
        "    Assign the name <name> to the current connection.",
        "SETINFO <option> <value>",
        "    Set client meta attr. Options are:",
        "    * LIB-NAME: the client lib name.",
        "    * LIB-VER: the client lib version.",
        "UNBLOCK <clientid> [TIMEOUT|ERROR]",
        "    Unblock the specified blocked client.",
        "TRACKING (ON|OFF) [REDIRECT <id>] [BCAST] [PREFIX <prefix> [...]]",
        "         [OPTIN] [OPTOUT] [NOLOOP]",
        "    Control server assisted client side caching.",
        "TRACKINGINFO",
        "    Report tracking status for the current connection.",
        "NO-EVICT (ON|OFF)",
        "    Protect current client connection from eviction.",
        "NO-TOUCH (ON|OFF)",
        "    Will not touch LRU/LFU stats when this mode is on.",
        "IMPORT-SOURCE (ON|OFF)",
        "    Mark this connection as an import source if import-mode is enabled.",
        "    Sync tools can set their connections into 'import-source' state to visit",
        "    expired keys.",
        "HELP",
        "    Print this help.",
    ]))
}

impl Engine {
    /// Memory of every registered connection that isn't closing, by Valkey's accounting:
    /// (id, memory, evictable). Replicas aren't evictable, nor `CLIENT NO-EVICT` clients, whose
    /// memory counts as the cron last measured it (`cron`: measure now). Only normal and pub/sub
    /// clients count toward `maxmemory-clients`.
    pub(crate) fn client_memory(&self, cron: bool) -> Vec<(u64, u64, bool)> {
        self.clients
            .by_id
            .iter()
            .filter(|(_, e)| !e.stats.killed.load(Ordering::Relaxed) && !e.stats.replica.load(Ordering::Relaxed))
            .map(|(&id, e)| {
                let evictable = !e.view.no_evict;
                let m = if evictable || cron {
                    let m = mem(&e.view, &Derived::of(self, id), Some(&e.stats), None).total;
                    e.stats.cron_mem.store(m, Ordering::Relaxed);
                    m
                } else {
                    e.stats.cron_mem.load(Ordering::Relaxed)
                };
                (id, m, evictable)
            })
            .collect()
    }

    /// `clientsCron`: idle timeouts and reply buffer resizing, for every client when there are
    /// few, otherwise a share of them per tick so each comes around about once a second.
    pub fn clients_cron(&mut self, now_ms: i64) {
        let n = self.clients.by_id.len();
        let per_tick = (n / self.cfg.hz.max(1) as usize).max(5);
        let start = self.clients.cron_cursor;
        let ids: Vec<u64> = self.clients.ids.range(start..).chain(self.clients.ids.range(..start)).take(per_tick).copied().collect();
        self.clients.cron_cursor = ids.last().map_or(0, |id| id + 1);
        let timeout = self.cfg.timeout;
        for id in ids {
            let e = &self.clients.by_id[&id];
            // `timeout`: close clients idle that long, except replicas, MONITOR, blocked and
            // pub/sub clients.
            let idle = now_ms / 1000 - e.stats.last_interaction.load(Ordering::Relaxed);
            if timeout > 0
                && idle > timeout as i64
                && !e.stats.replica.load(Ordering::Relaxed)
                && !e.view.monitor
                && e.view.subscriptions() == 0
                && !e.stats.postponed.load(Ordering::Relaxed)
                && !self.is_blocked(id)
            {
                e.stats.killed.store(true, Ordering::Relaxed);
                if let Some(s) = &e.sink {
                    s.kill();
                }
                continue;
            }
            e.stats.resize_query_buffer(idle);
            // Idle a while: the connection can give its buffers back (once per idle period).
            if idle >= TRIM_IDLE_SECS
                && !e.stats.trimmed.load(Ordering::Relaxed)
                && let Some(s) = &e.sink
            {
                e.stats.trimmed.store(true, Ordering::Relaxed);
                s.trim();
            }
            if !self.debug.reply_resizing {
                continue;
            }
            let (shrunk, expanded) = e.stats.resize_reply_buffer(now_ms, self.debug.reply_peak_reset_ms);
            self.stats.reply_buffer_shrinks += shrunk as u64;
            self.stats.reply_buffer_expands += expanded as u64;
        }
    }

    /// Memory of normal and pub/sub clients (INFO `mem_clients_normal`).
    pub fn clients_memory(&self) -> u64 {
        self.client_memory(false).iter().map(|c| c.1).sum()
    }

    /// `evictClients`: while normal and pub/sub clients use `maxmemory-clients` or more, close
    /// evictable ones, the largest first (by power-of-two memory bucket, from 32KB up).
    pub fn evict_clients(&mut self, cron: bool) {
        let limit = crate::config::client_eviction_limit(&self.cfg);
        if limit == 0 {
            return;
        }
        let clients = self.client_memory(cron);
        let mut total: u64 = clients.iter().map(|c| c.1).sum();
        if total < limit {
            return;
        }
        let bucket = |m: u64| (u64::BITS - m.leading_zeros()).clamp(15, 33);
        let mut order: Vec<(u64, u64)> = clients.iter().filter(|c| c.2).map(|c| (c.0, c.1)).collect();
        order.sort_by(|a, b| bucket(b.1).cmp(&bucket(a.1)).then(a.0.cmp(&b.0)));
        for (id, m) in order {
            if total < limit {
                break;
            }
            let Some(e) = self.clients.by_id.get(&id) else { continue };
            e.stats.killed.store(true, Ordering::Relaxed);
            if let Some(s) = &e.sink {
                s.kill();
            }
            total -= m;
            self.stats.evicted_clients += 1;
        }
    }
}
