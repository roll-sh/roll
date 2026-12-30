//! Moving a Redis' data in (`POST …/environments/{env}/data/copy` with a `redis://` or
//! `rediss://` source; Upstash's migration, Redis Cloud's replica import): every key of a Redis
//! somewhere else copied into the roll Redis the service is linked to.
//!
//! - **Where it runs.** A one-off container of the official `python` image (pinned by digest) on
//!   the environment's network, as the Postgres copy runs: none of the app's variables, metered
//!   to the service, a job (`job_…`) listed and canceled as one. [`TOOL`] speaks the Redis
//!   protocol itself (the standard library's sockets and TLS): `SCAN` the source, `PTTL` and
//!   `DUMP` each key, `RESTORE` it in the target with what's left of its time to live, a page of
//!   keys at a time, and a line every two seconds (`48000 of 120000 keys`).
//! - **The source's URL** is read as the Postgres copy reads it (a variable, or a `roll://`
//!   reference once), and reaches the container as variables only (`ROLL_COPY_SRC_*`): never a
//!   command line, the job's record, the log or an error. Outside roll it's dialed at the public
//!   address rolld checked (`HOSTADDR`, the name kept for TLS).
//! - **The target** is the link's own `REDIS_URL` (the branch's, in an environment with data of
//!   its own): roll Redis' `RESTORE` reads `DUMP`s up to RDB version 15, any Redis 7 or 8's.
//! - **Refused:** a target with keys in it, unless `into_existing`; then a key the target already
//!   has is kept as it is and counted, never replaced (`RESTORE` without `REPLACE`), so a copy that
//!   stopped can be run again. A key whose `DUMP` is over [`MAX_KEY_BYTES`], or a source that sends
//!   more than [`MAX_BYTES`] in all, stops the copy: whatever a source sends is read against a bound.
//! - **Not one transaction.** Redis has none across keys: a copy that fails leaves the keys it
//!   copied, and says so.
//!
//! An uploaded RDB file isn't taken yet.

use crate::data_copy::{EXIT_DUMP, EXIT_NOT_EMPTY, EXIT_RESTORE, EXIT_SOURCE, EXIT_TARGET, MARK, SIZE, Source, TIMEOUT, public_address};
use crate::logs::Stream;
use crate::model::{Job, LinkKind, RunStatus};
use crate::{Apps, Code, Error, Result};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The tool's image: Python's standard library has the sockets and TLS a copy needs. Pinned by
/// digest, never a tag that moves.
pub const IMAGE: &str = "python:3.13.18-alpine@sha256:9ef1a599f863231c3d91e941389bfdc4a2d6070557243d54df1a4e57015b960e";
/// The largest `DUMP` of one key a copy reads (the container holds it twice, in 1 GiB).
pub const MAX_KEY_BYTES: u64 = 256 << 20;
/// The most a copy reads from a source in all, keys' names and replies too.
pub const MAX_BYTES: u64 = 64 << 30;
/// The tool's exit code for a source past a bound.
const EXIT_LIMIT: i32 = 71;

/// What the container runs: `python3 -I`, the tool on its stdin. Each side's connection is in
/// its environment (`ROLL_COPY_SRC_*`, `ROLL_COPY_DST_*`).
///
/// The target is checked first (`DBSIZE`), then the source is read a page at a time: `PTTL` and
/// `DUMP` of each key pipelined, each `RESTORE`d as it's read (one key's bytes held at a time),
/// the target's answers read after the page. A key gone meanwhile is counted, not copied.
/// Every reply is read against a bound: a line of 64 KiB, a key's name of 1 MiB, a `DUMP` of
/// `ROLL_COPY_MAX_KEY_BYTES`, `ROLL_COPY_MAX_BYTES` from the source in all. What a server says
/// is shown only as 200 printable characters, after words of the tool's own, so no line it
/// sends starts with the result's mark.
const TOOL: &str = r#"
import os, socket, ssl, sys, time
E = os.environ
MAX_LINE, MAX_NAME, MAX_ITEMS = 1 << 16, 1 << 20, 1 << 16
MAX_KEY, BUDGET = int(E["ROLL_COPY_MAX_KEY_BYTES"]), int(E["ROLL_COPY_MAX_BYTES"])

class Stop(Exception):
    def __init__(self, code, at, why):
        self.code, self.at, self.why = code, at, why

class Err:
    def __init__(self, text):
        self.text = bytes(text)

def shown(x):
    s = x.decode("utf-8", "replace") if isinstance(x, (bytes, bytearray)) else str(x)
    return "".join(c if c.isprintable() else "?" for c in s)[:200]

def say(line):
    print(line, flush=True)

class Side:
    def __init__(self, p, code, at, name, budget):
        self.code, self.at, self.name, self.budget, self.read_bytes = code, at, name, budget, 0
        v = lambda k: E.get("ROLL_COPY_%s_%s" % (p, k), "")
        host = v("HOST")
        try:
            s = socket.create_connection((v("HOSTADDR") or host, int(v("PORT"))), timeout=20)
            if v("TLS") == "1":
                ctx = ssl.create_default_context()
                if v("VERIFY") == "0":
                    ctx.check_hostname = False
                    ctx.verify_mode = ssl.CERT_NONE
                s = ctx.wrap_socket(s, server_hostname=host)
            s.settimeout(300)
        except ssl.SSLError as e:
            raise Stop(code, at, "%s: TLS: %s" % (name, shown(e.reason or e)))
        except OSError as e:
            raise Stop(code, at, "%s couldn't be reached (%s)" % (name, shown(e)))
        self.s, self.f = s, s.makefile("rb", buffering=1 << 16)
        user, pw = v("USER"), v("PASSWORD")
        if pw:
            r = self.ask([b"AUTH", pw.encode()] if user in ("", "default") else [b"AUTH", user.encode(), pw.encode()])
            if isinstance(r, Err):
                raise Stop(code, at, "%s refused the URL's password" % name)
        if v("DB") not in ("", "0"):
            if isinstance(self.ask([b"SELECT", v("DB").encode()]), Err):
                raise Stop(code, at, "%s has no database %s" % (name, v("DB")))

    def io(self, f, *a):
        try:
            return f(*a)
        except OSError as e:
            raise Stop(self.code, self.at, "%s stopped answering (%s)" % (self.name, shown(e)))

    def send(self, cmd):
        # A large last argument (a DUMP) goes as it is, never copied into one buffer with the rest.
        head = [b"*%d\r\n" % len(cmd)]
        for a in cmd[:-1]:
            head += [b"$%d\r\n" % len(a), a, b"\r\n"]
        last = cmd[-1]
        head.append(b"$%d\r\n" % len(last))
        if len(last) < MAX_LINE:
            self.io(self.s.sendall, b"".join(head + [last, b"\r\n"]))
            return
        self.io(self.s.sendall, b"".join(head))
        self.io(self.s.sendall, last)
        self.io(self.s.sendall, b"\r\n")

    def take(self, n):
        self.read_bytes += n
        if self.budget and self.read_bytes > BUDGET:
            raise Stop(71, "limit", "%s sent more than a copy reads (%d GiB)" % (self.name, BUDGET >> 30))

    def read(self, limit=MAX_LINE, depth=0):
        l = self.io(self.f.readline, MAX_LINE)
        self.take(len(l))
        if not l.endswith(b"\r\n"):
            raise Stop(self.code, self.at, "%s %s" % (self.name, "closed the connection" if not l else "sent a line a copy doesn't read"))
        t, rest = l[:1], l[1:-2]
        if t == b"+":
            return bytes(rest)
        if t == b"-":
            return Err(rest)
        try:
            n = int(rest)
        except ValueError:
            raise Stop(self.code, self.at, "%s sent a reply a copy doesn't read" % self.name)
        if t == b":":
            return n
        if t == b"$":
            if n < 0:
                return None
            if n > limit:
                raise Stop(71, "limit", "%s sent a value of %d bytes, more than a copy reads (%d MiB a key)" % (self.name, n, limit >> 20))
            self.take(n + 2)
            b = self.io(self.f.read, n)
            if len(b) != n or self.io(self.f.read, 2) != b"\r\n":
                raise Stop(self.code, self.at, "%s closed the connection" % self.name)
            return b
        if t == b"*" and depth < 2:
            if n < 0:
                return None
            if n > MAX_ITEMS:
                raise Stop(71, "limit", "%s sent a list of %d, more than a copy reads" % (self.name, n))
            return [self.read(limit, depth + 1) for _ in range(n)]
        raise Stop(self.code, self.at, "%s sent a reply a copy doesn't read" % self.name)

    def ask(self, cmd, limit=MAX_LINE):
        self.send(cmd)
        return self.read(limit)

def count(side, r, what):
    if isinstance(r, Err):
        raise Stop(side.code, side.at, "%s refused %s (%s)" % (side.name, what, shown(r.text)))
    if not isinstance(r, int):
        raise Stop(side.code, side.at, "%s answered %s with something a copy doesn't read" % (side.name, what))
    return r

def main():
    into = E.get("ROLL_COPY_INTO_EXISTING") == "1"
    dst = Side("DST", 65, "target", "the target", False)
    n = count(dst, dst.ask([b"DBSIZE"]), "DBSIZE")
    if n > 0 and not into:
        say("roll-copy: refused keys=%d" % n)
        return 64
    src = Side("SRC", 66, "source", "the source", True)
    total = count(src, src.ask([b"DBSIZE"]), "DBSIZE")
    say("the source has %d keys" % total)
    src.code, src.at, dst.code, dst.at = 68, "read", 67, "restore"
    copied = kept = gone = size = 0
    cursor, last = b"0", time.monotonic()
    while True:
        r = src.ask([b"SCAN", cursor, b"COUNT", b"200"], MAX_NAME)
        if isinstance(r, Err):
            raise Stop(68, "read", "the source refused SCAN (%s)" % shown(r.text))
        if not (isinstance(r, list) and len(r) == 2 and isinstance(r[0], bytes) and isinstance(r[1], list) and all(isinstance(k, bytes) for k in r[1])):
            raise Stop(68, "read", "the source answered SCAN with something a copy doesn't read")
        cursor, keys = r
        for k in keys:
            src.send([b"PTTL", k])
            src.send([b"DUMP", k])
        sent = 0
        for k in keys:
            ttl, dump = src.read(), src.read(MAX_KEY)
            for x in (ttl, dump):
                if isinstance(x, Err):
                    raise Stop(68, "read", "the source refused PTTL or DUMP (%s)" % shown(x.text))
            if dump is None or ttl == -2:
                gone += 1
                continue
            if not isinstance(ttl, int) or not isinstance(dump, bytes):
                raise Stop(68, "read", "the source answered DUMP with something a copy doesn't read")
            size += len(dump)
            dst.send([b"RESTORE", k, b"%d" % max(ttl, 0), dump])
            sent += 1
        for _ in range(sent):
            r = dst.read()
            if isinstance(r, Err):
                if r.text.startswith(b"BUSYKEY"):
                    kept += 1
                    continue
                raise Stop(67, "restore", "the target refused a key (%s)" % shown(r.text))
            copied += 1
        if cursor == b"0" or time.monotonic() - last >= 2:
            say("%d of %d keys" % (copied + kept, total))
            last = time.monotonic()
        if cursor == b"0":
            break
    say("roll-copy: ok keys=%d kept=%d gone=%d bytes=%d" % (copied, kept, gone, size))
    return 0

try:
    code = main()
except Stop as s:
    say(s.why)
    say("roll-copy: failed at=%s" % s.at)
    code = s.code
sys.exit(code)
"#;

/// What the container runs: the tool, read from this command's own heredoc (no part of either
/// side's connection is in it).
fn command() -> String {
    format!("exec python3 -I - <<'ROLL_COPY_TOOL'{TOOL}ROLL_COPY_TOOL\n")
}

/// One side's connection, as the tool takes it. Its `Debug` shows no part of it.
#[derive(Clone, PartialEq)]
struct Endpoint {
    host: String,
    /// The address to dial instead of resolving `host` (which stays the name TLS checks).
    hostaddr: String,
    port: u16,
    tls: bool,
    /// Whether TLS checks the server's certificate (`ssl_cert_reqs=none`: Heroku Redis' own).
    verify: bool,
    user: String,
    password: String,
    /// The database's number, as `SELECT` takes it ("" for the server's first).
    db: String,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Endpoint(<redacted>)")
    }
}

impl Endpoint {
    /// A `redis://` or `rediss://` URL's parts. `what` names the side in an error, which never
    /// holds any of the URL but a query parameter's name.
    fn parse(url: &url::Url, what: &str) -> Result<Endpoint> {
        let bad = |why: &str| Error::BadRequest(format!("{what} {why}"));
        let tls = match url.scheme() {
            "redis" => false,
            "rediss" => true,
            _ => return Err(bad("isn't a redis:// or rediss:// URL")),
        };
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8().map(|c| c.into_owned()).map_err(|_| bad("has a part that isn't UTF-8"));
        let host = url.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string()).filter(|h| !h.is_empty() && !h.contains(',')).ok_or_else(|| bad("names no host"))?;
        let db = dec(url.path().trim_start_matches('/'))?;
        if !(db.is_empty() || (db.len() <= 5 && db.bytes().all(|b| b.is_ascii_digit()))) {
            return Err(bad("names a database that isn't a number"));
        }
        let mut e = Endpoint { host, hostaddr: String::new(), port: url.port().unwrap_or(6379), tls, verify: true, user: dec(url.username())?, password: url.password().map(dec).transpose()?.unwrap_or_default(), db };
        for (k, v) in url.query_pairs() {
            match (k.as_ref(), v.to_ascii_lowercase().as_str()) {
                ("ssl_cert_reqs", "none") if tls => e.verify = false,
                ("ssl_cert_reqs", "required") if tls => {}
                ("ssl_cert_reqs", _) => return Err(bad("has an ssl_cert_reqs that isn't none or required (of a rediss:// URL)")),
                (other, _) => return Err(bad(&format!("has a parameter a copy doesn't take ({other}): ssl_cert_reqs is"))),
            }
        }
        if [&e.host, &e.user, &e.password].iter().any(|p| p.contains('\0') || p.contains('\n')) {
            return Err(bad("has a part with a line break in it"));
        }
        Ok(e)
    }

    /// As the container's variables, under `ROLL_COPY_<side>_`. `ADDRESS` (nothing reads it in
    /// the container) is where the runtime sees which of this node's link relays it needs.
    fn vars(&self, side: &str) -> Vec<(String, String)> {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        [
            ("ADDRESS", format!("{}:{}", self.host, self.port)),
            ("HOST", self.host.clone()),
            ("HOSTADDR", self.hostaddr.clone()),
            ("PORT", self.port.to_string()),
            ("TLS", flag(self.tls)),
            ("VERIFY", flag(self.verify)),
            ("USER", self.user.clone()),
            ("PASSWORD", self.password.clone()),
            ("DB", self.db.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (format!("ROLL_COPY_{side}_{k}"), v))
        .collect()
    }
}

impl Apps {
    /// A Redis copy, after `start_data_copy`'s checks of the environment and the source's URL
    /// read: `redis` are the service's Redis links (the one `link` named).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_redis_copy(
        self: &Arc<Self>,
        svc: &crate::store::ServiceRow,
        row: &crate::store::EnvRow,
        live: &Arc<crate::live::EnvLive>,
        deployment: &str,
        from: &Source,
        url: &url::Url,
        mut redis: Vec<crate::store::LinkRow>,
        own_data: bool,
        branches: Vec<(LinkKind, String, crate::integrations::Minted)>,
        into_existing: bool,
    ) -> Result<Job> {
        let (service, env) = (svc.id.as_str(), row.name.as_str());
        let (target_ref, minted) = match redis.len() {
            0 => return Err(Error::BadRequest(format!("{} isn't linked to a Redis for a redis:// source: roll apps link redis <database> -s {}", svc.name, svc.name))),
            1 => redis.pop().map(|l| (l.1, l.3)).expect("one"),
            _ => return Err(Error::BadRequest(format!("{} is linked to {}: say which with link", svc.name, redis.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join(", ")))),
        };
        let mut source = Endpoint::parse(url, "the source")?;
        if self.cfg.allow_private {
            // The operator allows private addresses (local development): one on this host's
            // loopback is reached as a link's is.
            let reached = url::Url::parse(&self.deps.runtime.reach(url.as_str())).map_err(|_| Error::Internal("the source's address couldn't be rewritten for the container".into()))?;
            source = Endpoint::parse(&reached, "the source")?;
        } else {
            source.hostaddr = public_address(url).await?;
        }
        // The link's own URL, or its branch's in an environment with data of its own.
        let branch = branches.into_iter().find(|(k, r, _)| *k == LinkKind::Redis && *r == target_ref).map(|(_, _, m)| m);
        let target_url = match (branch, own_data) {
            (Some(b), _) => b.vars.into_iter().find(|(k, _)| k == "REDIS_URL").map(|(_, v)| v),
            (None, true) => return Err(Error::Refused(Code::NotDeployed, format!("{env} has data of its own and no branch of {target_ref} yet: deploy it first"))),
            (None, false) => self.link_values(svc, LinkKind::Redis, &target_ref, env, minted).await.ok().and_then(|v| v.into_iter().find(|(k, _)| k == "REDIS_URL").map(|(_, v)| v)),
        }
        .ok_or_else(|| Error::Conflict(format!("redis {target_ref}'s URL couldn't be read")))?;
        let target = url::Url::parse(&self.deps.runtime.reach(&target_url)).map_err(|_| Error::Conflict(format!("redis {target_ref}'s URL doesn't parse"))).and_then(|u| Endpoint::parse(&u, "the linked Redis' URL"))?;
        if (target.host.as_str(), target.port, target.db.trim_start_matches('0')) == (source.host.as_str(), source.port, source.db.trim_start_matches('0')) {
            return Err(Error::BadRequest("the source is the database it would copy into".into()));
        }
        let slot = self.copy_slot(service, env)?;
        let mut vars = source.vars("SRC");
        vars.extend(target.vars("DST"));
        vars.extend([
            ("ROLL_COPY_KIND".to_string(), "redis".to_string()),
            ("ROLL_COPY_INTO_EXISTING".into(), if into_existing { "1" } else { "0" }.into()),
            ("ROLL_COPY_MAX_KEY_BYTES".into(), MAX_KEY_BYTES.to_string()),
            ("ROLL_COPY_MAX_BYTES".into(), MAX_BYTES.to_string()),
        ]);

        let what = match from {
            Source::Var(v) => format!("data copy: {v} into redis {target_ref}"),
            Source::Ref(r) => format!("data copy: {r} into redis {target_ref}"),
        };
        let (sid, e, dep) = (service.to_string(), env.to_string(), deployment.to_string());
        let job = self.db(move |s| s.add_job(&sid, &e, &dep, &what, 1, 0, 1)).await?;
        {
            let mut running = self.running_jobs.lock();
            running.insert(job.id.clone(), crate::env_key(service, env));
            self.copies.lock().insert(job.id.clone());
        }
        // The job holds the environment's one copy now.
        drop(slot);
        // Its log never shows either side's password or the target's URL, whatever is printed.
        let log_key = format!("job:{}", job.id);
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let secrets: Vec<String> = [source.password.clone(), enc(&source.password), target.password.clone(), enc(&target.password), target_url].into_iter().filter(|s| s.len() >= 4).collect();
        self.logs.redact(&log_key, &job.deployment, secrets);
        let log = self.logs.sink(log_key.clone(), Stream::Stdout);
        log.stream(Stream::System).line(format!("{} ({}; key by key with DUMP and RESTORE, each with what's left of its time to live)", job.command, IMAGE.split('@').next().unwrap_or(IMAGE)));
        let cancel = CancellationToken::new();
        self.cancels.lock().insert(job.id.clone(), cancel.clone());
        let (this, live, id, sid, since) = (self.clone(), live.clone(), job.id.clone(), service.to_string(), self.stay(service));
        tokio::spawn(async move {
            let began = std::time::Instant::now();
            let sys = log.stream(Stream::System);
            let ran = match this.job_slots.clone().acquire_owned().await {
                Err(_) => Err(anyhow::anyhow!("this node is shutting down")),
                Ok(_slot) => live.run_tool(IMAGE, &command(), vars, SIZE, TIMEOUT, log.clone(), cancel).await,
            };
            let (status, code) = match ran {
                Ok(e) if e.canceled => (RunStatus::Canceled, None),
                Ok(e) if e.timed_out => (RunStatus::TimedOut, None),
                Ok(e) if e.code == Some(0) => (RunStatus::Succeeded, Some(0)),
                Ok(e) => (RunStatus::Failed, e.code),
                Err(err) => {
                    sys.line(format!("the copy didn't start: {err:#}"));
                    (RunStatus::Failed, None)
                }
            };
            this.logs.flush().await;
            let said = this.logs.tail(&log_key, 50, None).await.into_iter().rev().find_map(|l| l.text.strip_prefix(MARK).map(|r| r.trim().to_string()));
            let field = |name: &str| said.as_deref().and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=')?.parse::<u64>().ok())).unwrap_or(0);
            let stay = "the keys copied before it stay: copy again with into_existing (--into-existing) to go on, keeping those";
            match (status, code) {
                (RunStatus::Succeeded, _) => {
                    let mut line = format!("copied {} keys ({:.1} MiB) in {:.1} s", field("keys"), field("bytes") as f64 / (1 << 20) as f64, began.elapsed().as_secs_f64());
                    if field("kept") > 0 {
                        line += &format!("; kept {} keys redis {target_ref} already had, as they were", field("kept"));
                    }
                    if field("gone") > 0 {
                        line += &format!("; {} expired or were deleted on the source as it ran", field("gone"));
                    }
                    sys.line(line);
                }
                (RunStatus::Failed, Some(EXIT_NOT_EMPTY)) => sys.line(format!("refused: redis {target_ref} isn't empty (it has {} keys). Nothing was copied; into_existing (--into-existing) copies into it anyway, keeping the keys it has", field("keys"))),
                (RunStatus::Failed, Some(EXIT_TARGET)) => sys.line(format!("failed: redis {target_ref} couldn't be reached or signed in to (the line above says which). Nothing was copied")),
                (RunStatus::Failed, Some(EXIT_SOURCE)) => sys.line("failed: the source couldn't be reached, signed in to or read (the line above says which). Nothing was copied"),
                (RunStatus::Failed, Some(EXIT_RESTORE)) => sys.line(format!("failed: redis {target_ref} refused a key or stopped answering (the line above says which); {stay}")),
                (RunStatus::Failed, Some(EXIT_DUMP)) => sys.line(format!("failed: reading the source stopped (the line above says why); {stay}")),
                (RunStatus::Failed, Some(EXIT_LIMIT)) => sys.line(format!("stopped: the source sent more than a copy reads (the line above says which bound); {stay}")),
                (RunStatus::Failed, c) => sys.line(format!("failed ({}); {stay}", c.map_or("no exit code".into(), |c| format!("exit {c}")))),
                (s, _) => sys.line(format!("{}; {stay}", s.as_str())),
            }
            this.cancels.lock().remove(&id);
            this.running_jobs.lock().remove(&id);
            this.copies.lock().remove(&id);
            let id2 = id.clone();
            if let Some(end) = this.end_of(&sid, since, status) {
                let _ = this.db(move |s| s.finish_job(&id2, end, code)).await;
            }
            this.changed(&sid);
            this.logs.flush().await;
            this.logs.retire(&log_key);
        });
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(u: &str) -> Result<Endpoint> {
        Endpoint::parse(&url::Url::parse(u).unwrap(), "the source")
    }

    #[test]
    fn a_url_becomes_the_tools_variables_and_nothing_else_of_it_is_taken() {
        let e = endpoint("rediss://default:p%2Fw@eu1-up.upstash.io:6380/2?ssl_cert_reqs=none").unwrap();
        assert_eq!((e.host.as_str(), e.port, e.user.as_str(), e.password.as_str(), e.db.as_str(), e.tls, e.verify), ("eu1-up.upstash.io", 6380, "default", "p/w", "2", true, false));
        let e = endpoint("redis://:pw@[2001:db8::1]").unwrap();
        assert_eq!((e.host.as_str(), e.port, e.user.as_str(), e.tls, e.verify), ("2001:db8::1", 6379, "", false, true));
        assert!(e.vars("SRC").contains(&("ROLL_COPY_SRC_PASSWORD".to_string(), "pw".to_string())));
        for bad in ["redis://u:p@h/x", "redis://u:p@h?ssl_cert_reqs=none", "rediss://u:p@h?ssl_cert_reqs=maybe", "rediss://u:p@h?ssl_ca_certs=/etc/passwd", "postgres://u:p@h/d", "redis:///0"] {
            let e = endpoint(bad).unwrap_err().to_string();
            assert!(!e.contains("u:p") && !e.contains("/etc"), "{e}");
        }
        assert_eq!(format!("{e:?}"), "Endpoint(<redacted>)");
    }
}
