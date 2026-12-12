//! roll's bridge for a stdio MCP server (docs/mcp.md, "stdio servers"): it runs the server's
//! command as one child process and serves MCP's Streamable HTTP on `$PORT` (`/mcp`), so roll's
//! gateway reaches it as it reaches a remote upstream, through roll apps.
//!
//! - **One child, one MCP session with it.** A stdio server takes one client. The first
//!   `initialize` goes to the child and its result is kept; every later HTTP session (another
//!   node's gateway, a session opened again) gets that result and a session id of its own, and
//!   the child is never initialized twice. Requests from every session share the child: the
//!   bridge gives each its own id on the way in and puts the caller's back on the way out.
//! - **Nothing goes to the child that a client couldn't.** What the child asks of a client
//!   (sampling, roots, elicitation) is answered with an error: roll's gateway declares none of it
//!   to an upstream that runs here. Its notifications aren't passed on (nothing streams back).
//! - **The child's end is the bridge's.** When its output ends, the bridge exits, so roll apps
//!   starts the instance again; every session is gone, and the gateway opens one again (404).
//! - **Only roll's gateway calls it.** Every request carries `Authorization: Bearer
//!   $ROLL_BRIDGE_TOKEN` (compared in constant time) or gets a 401: the closed network an
//!   instance is on is shared by its project's other closed services, which never pass the
//!   gateway's rules, lockdown or audit. Without a token of at least 32 bytes the bridge doesn't
//!   start, and the server's process never sees it.
//! - **Bounded.** A request body is at most 8 MiB, a line from the child at most 16 MiB; a request
//!   waits five minutes for its answer at most.
//! - **It says what the build installed.** A package's build writes what it installed (its
//!   lockfile, and which packages have provenance) to `/opt/roll/packages.json`. The bridge reads
//!   it once, before the server starts, and answers it on `GET /roll/packages` (the same bearer),
//!   so the gateway keeps that lockfile for the next build (docs/mcp.md, "stdio servers").
//!
//! One file, std only: a stdio upstream's image builds it with `rustc` (`apps_build::mcp_stdio`),
//! so nothing is fetched to make it.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const BODY_MAX: usize = 8 << 20;
const LINE_MAX: usize = 16 << 20;
const HEAD_MAX: usize = 64 << 10;
const WAIT: Duration = Duration::from_secs(300);
const SESSIONS_MAX: usize = 4096;
const DEPTH_MAX: usize = 128;
/// As `roll_mcp_bridge::TOKEN_VAR` and `TOKEN_MIN` (this file is built alone, without the crate).
const TOKEN_VAR: &str = "ROLL_BRIDGE_TOKEN";
const TOKEN_MIN: usize = 32;
/// As `roll_mcp_bridge::PACKAGES_FILE` and `PACKAGES_PATH`.
const PACKAGES_FILE: &str = "/opt/roll/packages.json";
const PACKAGES_PATH: &str = "/roll/packages";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match args.first().map(String::as_str) {
        Some("--") => &args[1..],
        _ => &args[..],
    };
    if cmd.is_empty() {
        eprintln!("roll-mcp-bridge: usage: roll-mcp-bridge -- <command> [arguments…]");
        std::process::exit(2);
    }
    let token = match std::env::var(TOKEN_VAR) {
        Ok(t) if t.len() >= TOKEN_MIN => t,
        _ => {
            eprintln!("roll-mcp-bridge: ${TOKEN_VAR} isn't set to a token of at least {TOKEN_MIN} bytes: not starting (only roll's gateway may call the server)");
            std::process::exit(2);
        }
    };
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(8080);
    // Read before the server's process starts: nothing of the server's has run yet.
    let packages = read_packages(std::path::Path::new(PACKAGES_FILE));
    let bridge = match Bridge::start(cmd, token, packages, || {
        eprintln!("roll-mcp-bridge: the server's output ended (it exited): stopping");
        std::process::exit(1);
    }) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("roll-mcp-bridge: {} couldn't be started: {e}", cmd[0]);
            std::process::exit(1);
        }
    };
    let listener = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("roll-mcp-bridge: port {port}: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("roll-mcp-bridge: serving {} on port {port} (/mcp)", cmd[0]);
    serve(listener, bridge);
}

/// Each connection on its own thread: one request, then closed.
fn serve(listener: TcpListener, bridge: Arc<Bridge>) {
    for conn in listener.incoming().flatten() {
        let bridge = bridge.clone();
        std::thread::spawn(move || {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(60)));
            handle(conn, &bridge);
        });
    }
}

struct Bridge {
    /// The bearer every request must carry.
    token: String,
    stdin: Mutex<ChildStdin>,
    /// Requests sent to the child, by the id the bridge gave them: who waits for the answer.
    pending: Mutex<HashMap<u64, mpsc::Sender<Json>>>,
    next: AtomicU64,
    /// The child's `initialize` result, once it gave one; held while the first is under way.
    init: Mutex<Option<Json>>,
    /// The child was told `notifications/initialized`.
    told: AtomicBool,
    sessions: Mutex<HashSet<String>>,
    /// What the build installed ([`PACKAGES_FILE`]), as it was before the server started.
    packages: Option<String>,
}

/// The build's record of what it installed: a JSON object of at most [`BODY_MAX`] bytes, or none.
fn read_packages(path: &std::path::Path) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(path).ok()?.take(BODY_MAX as u64 + 1).read_to_string(&mut text).ok()?;
    (text.len() <= BODY_MAX && matches!(Json::parse(text.trim()), Some(Json::Obj(_)))).then_some(text)
}

impl Bridge {
    /// Start `cmd` (its first word the program, never through a shell) with this process's
    /// environment but the bridge's token, and read what it writes. `ended` runs when its output
    /// ends.
    fn start(cmd: &[String], token: String, packages: Option<String>, ended: impl FnOnce() + Send + 'static) -> std::io::Result<Arc<Bridge>> {
        let mut child = Command::new(&cmd[0]).args(&cmd[1..]).env_remove(TOKEN_VAR).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let (stdin, stdout) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
        let bridge = Arc::new(Bridge { token, stdin: Mutex::new(stdin), pending: Mutex::new(HashMap::new()), next: AtomicU64::new(1), init: Mutex::new(None), told: AtomicBool::new(false), sessions: Mutex::new(HashSet::new()), packages });
        let reader = bridge.clone();
        std::thread::spawn(move || {
            let mut out = BufReader::new(stdout);
            while let Some(line) = read_line(&mut out) {
                reader.heard(&line);
            }
            reader.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let _ = child.wait();
            ended();
        });
        Ok(bridge)
    }

    /// One line the child wrote: an answer to a request goes to whoever waits for it; a request of
    /// its own is answered here; anything else (a notification, a line that isn't JSON) is dropped.
    fn heard(&self, line: &[u8]) {
        let Ok(text) = std::str::from_utf8(line) else { return };
        let Some(msg) = Json::parse(text.trim()) else { return };
        let (id, method) = (msg.get("id"), msg.get("method").and_then(Json::as_str));
        match (id, method) {
            (Some(id), Some(method)) => {
                let answer = if method == "ping" {
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{}}}}", id.write())
                } else {
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32601,\"message\":\"roll's gateway answers no request from a server it runs\"}}}}", id.write())
                };
                let _ = self.send(&answer);
            }
            (Some(Json::Num(n)), None) => {
                let waiter = n.parse::<u64>().ok().and_then(|n| self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&n));
                if let Some(w) = waiter {
                    let _ = w.send(msg);
                }
            }
            _ => {}
        }
    }

    /// One line to the child.
    fn send(&self, line: &str) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    /// Send a request to the child under an id of the bridge's, and wait for its answer: the
    /// answer with the caller's id back, or why there's none.
    fn ask(&self, mut msg: Json) -> Result<Json, &'static str> {
        let theirs = msg.get("id").cloned().ok_or("not a request")?;
        let ours = self.next.fetch_add(1, Ordering::Relaxed);
        msg.set("id", Json::Num(ours.to_string()));
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(ours, tx);
        if self.send(&msg.write()).is_err() {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&ours);
            return Err("the server isn't reading its input");
        }
        match rx.recv_timeout(WAIT) {
            Ok(mut answer) => {
                answer.set("id", theirs);
                Ok(answer)
            }
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&ours);
                Err("the server didn't answer")
            }
        }
    }

    /// `initialize`: the child's own the first time, its kept result after.
    fn initialize(&self, msg: Json) -> Result<Json, &'static str> {
        let theirs = msg.get("id").cloned().ok_or("not a request")?;
        let mut init = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(result) = init.as_ref() {
            return Ok(Json::Obj(vec![("jsonrpc".into(), Json::Str("2.0".into())), ("id".into(), theirs), ("result".into(), result.clone())]));
        }
        let answer = self.ask(msg)?;
        if let Some(result) = answer.get("result") {
            *init = Some(result.clone());
        }
        Ok(answer)
    }

    fn new_session(&self) -> String {
        let id = random_hex();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.len() >= SESSIONS_MAX {
            sessions.clear();
        }
        sessions.insert(id.clone());
        id
    }
}

/// A line of at most [`LINE_MAX`] bytes (a longer one is skipped whole), or `None` at the end.
fn read_line(r: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut over = false;
    loop {
        let buf = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if buf.is_empty() {
            return (!line.is_empty() && !over).then_some(line);
        }
        let (take, end) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (buf.len(), false),
        };
        if !over && line.len() + take <= LINE_MAX {
            line.extend_from_slice(&buf[..take]);
        } else {
            over = true;
            line.clear();
        }
        r.consume(take + usize::from(end));
        if end {
            if over {
                over = false;
                continue;
            }
            return Some(line);
        }
    }
}

fn random_hex() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        b = t.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

struct Asked {
    method: String,
    path: String,
    session: Option<String>,
    /// `Authorization: Bearer <this>`.
    bearer: Option<String>,
    body: Vec<u8>,
}

/// Read one request from `conn` and answer it.
fn handle(mut conn: TcpStream, bridge: &Bridge) {
    let answer = match read_request(&mut conn) {
        Ok(req) => route(bridge, req),
        Err((status, why)) => Answer::error(status, why),
    };
    let _ = conn.write_all(&answer.bytes());
    let _ = conn.flush();
}

struct Answer {
    status: u16,
    body: String,
    session: Option<String>,
}

impl Answer {
    fn json(status: u16, body: String) -> Answer {
        Answer { status, body, session: None }
    }

    /// A JSON-RPC error with no id: about the request itself.
    fn error(status: u16, why: &str) -> Answer {
        Answer::json(status, format!("{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32600,\"message\":{}}}}}", Json::Str(escape(why)).write()))
    }

    fn bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            411 => "Length Required",
            413 => "Content Too Large",
            502 => "Bad Gateway",
            504 => "Gateway Timeout",
            _ => "",
        };
        let mut head = format!("HTTP/1.1 {} {reason}\r\nConnection: close\r\nContent-Length: {}\r\n", self.status, self.body.len());
        if !self.body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        if self.status == 401 {
            head.push_str("WWW-Authenticate: Bearer\r\n");
        }
        if self.status == 405 {
            head.push_str("Allow: POST, DELETE\r\n");
        }
        if let Some(s) = &self.session {
            head.push_str(&format!("Mcp-Session-Id: {s}\r\n"));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(self.body.as_bytes());
        out
    }
}

/// Whether `given` is `expected`, in time that depends on `expected`'s length alone.
fn same(given: &[u8], expected: &[u8]) -> bool {
    let mut diff = u8::from(given.len() != expected.len());
    for (i, e) in expected.iter().enumerate() {
        diff |= e ^ given.get(i).copied().unwrap_or(!e);
    }
    diff == 0
}

fn route(bridge: &Bridge, req: Asked) -> Answer {
    if !req.bearer.as_deref().is_some_and(|b| same(b.as_bytes(), bridge.token.as_bytes())) {
        return Answer::error(401, "only roll's gateway calls this server");
    }
    if req.path.split('?').next() == Some(PACKAGES_PATH) {
        return match (req.method.as_str(), &bridge.packages) {
            ("GET", Some(p)) => Answer::json(200, p.clone()),
            ("GET", None) => Answer::error(404, "this image's build recorded no packages"),
            _ => Answer::json(405, String::new()),
        };
    }
    if req.path.split('?').next() != Some("/mcp") {
        return Answer::error(404, "this is an MCP server: POST /mcp");
    }
    match req.method.as_str() {
        "POST" => {}
        "DELETE" => {
            if let Some(s) = &req.session {
                bridge.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(s);
            }
            return Answer::json(200, String::new());
        }
        _ => return Answer::json(405, String::new()),
    }
    let Some(msg) = std::str::from_utf8(&req.body).ok().and_then(|t| Json::parse(t.trim())) else { return Answer::error(400, "the body isn't JSON") };
    if !matches!(msg, Json::Obj(_)) {
        return Answer::error(400, "one JSON-RPC message per request (no batches)");
    }
    let method = msg.get("method").and_then(Json::as_str);
    let request = msg.get("id").is_some();
    if method.as_deref() == Some("initialize") && request {
        return match bridge.initialize(msg) {
            Ok(a) => Answer { status: 200, body: a.write(), session: Some(bridge.new_session()) },
            Err(why) => Answer::error(502, why),
        };
    }
    // A session this bridge doesn't know (it started again): the client opens one again.
    if let Some(s) = &req.session
        && !bridge.sessions.lock().unwrap_or_else(|e| e.into_inner()).contains(s)
    {
        return Answer::error(404, "no such session: initialize again");
    }
    match (method, request) {
        // The child hears `initialized` once, after its one `initialize`; other notifications
        // (a cancellation names a request by the caller's id, which the child never saw) stay here.
        (Some(m), false) => {
            if m == "notifications/initialized" && !bridge.told.swap(true, Ordering::SeqCst) {
                let _ = bridge.send(&msg.write());
            }
            Answer::json(202, String::new())
        }
        (Some(_), true) => match bridge.ask(msg) {
            Ok(a) => Answer::json(200, a.write()),
            Err(why) => Answer::error(if why == "the server didn't answer" { 504 } else { 502 }, why),
        },
        // A client's answer to a request the child never got to make through here.
        (None, _) => Answer::json(202, String::new()),
    }
}

fn read_request(conn: &mut TcpStream) -> Result<Asked, (u16, &'static str)> {
    let mut r = BufReader::new(conn);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = r.by_ref().take(HEAD_MAX as u64).read_until(b'\n', &mut line).map_err(|_| (400, "the request couldn't be read"))?;
        if n == 0 {
            return Err((400, "the request ended early"));
        }
        head.extend_from_slice(&line);
        if head.len() > HEAD_MAX {
            return Err((413, "the request's head is too large"));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
    let (mut length, mut chunked, mut session, mut bearer) = (None, false, None, None);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = Some(v.parse::<usize>().map_err(|_| (400, "a Content-Length that isn't a number"))?),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            "mcp-session-id" => session = Some(v.to_string()),
            "authorization" => bearer = v.split_once(' ').filter(|(s, _)| s.eq_ignore_ascii_case("bearer")).map(|(_, t)| t.trim().to_string()),
            _ => {}
        }
    }
    let body = if chunked {
        read_chunked(&mut r)?
    } else {
        let n = length.unwrap_or(0);
        if n > BODY_MAX {
            return Err((413, "the body is over 8 MiB"));
        }
        let mut b = vec![0; n];
        r.read_exact(&mut b).map_err(|_| (400, "the body ended early"))?;
        b
    };
    Ok(Asked { method, path, session, bearer, body })
}

fn read_chunked(r: &mut impl BufRead) -> Result<Vec<u8>, (u16, &'static str)> {
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        r.by_ref().take(1024).read_line(&mut size).map_err(|_| (400, "a chunk couldn't be read"))?;
        let n = usize::from_str_radix(size.trim().split(';').next().unwrap_or(""), 16).map_err(|_| (400, "a chunk's size isn't a number"))?;
        if n == 0 {
            // Trailers, up to the blank line.
            loop {
                let mut t = String::new();
                let got = r.by_ref().take(HEAD_MAX as u64).read_line(&mut t).map_err(|_| (400, "the trailers couldn't be read"))?;
                if got == 0 || t.trim().is_empty() {
                    return Ok(body);
                }
            }
        }
        if body.len() + n > BODY_MAX {
            return Err((413, "the body is over 8 MiB"));
        }
        let at = body.len();
        body.resize(at + n, 0);
        r.read_exact(&mut body[at..]).map_err(|_| (400, "a chunk ended early"))?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf).map_err(|_| (400, "a chunk ended early"))?;
    }
}

/// JSON as it was written: strings keep their escapes and numbers their digits, so what passes
/// through is sent on exactly, written compactly (one line).
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    /// The text between the quotes, escapes kept.
    Str(String),
    Arr(Vec<Json>),
    /// Keys as written, escapes kept.
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Option<Json> {
        let mut p = Parser { s: text.as_bytes(), at: 0 };
        let v = p.value(0)?;
        p.ws();
        (p.at == p.s.len()).then_some(v)
    }

    /// A member of an object, its key read with its escapes undone.
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.iter().find(|(k, _)| unescape(k).as_deref() == Some(key)).map(|(_, v)| v),
            _ => None,
        }
    }

    fn set(&mut self, key: &str, value: Json) {
        if let Json::Obj(m) = self {
            match m.iter_mut().find(|(k, _)| unescape(k).as_deref() == Some(key)) {
                Some((_, v)) => *v = value,
                None => m.push((key.to_string(), value)),
            }
        }
    }

    fn as_str(&self) -> Option<String> {
        match self {
            Json::Str(s) => unescape(s),
            _ => None,
        }
    }

    fn write(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => out.push_str(n),
            Json::Str(s) => {
                out.push('"');
                out.push_str(s);
                out.push('"');
            }
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write_to(out);
                }
                out.push(']');
            }
            Json::Obj(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    out.push_str(k);
                    out.push_str("\":");
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.at < self.s.len() && matches!(self.s[self.at], b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn eat(&mut self, lit: &[u8]) -> bool {
        let ok = self.s[self.at..].starts_with(lit);
        if ok {
            self.at += lit.len();
        }
        ok
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > DEPTH_MAX {
            return None;
        }
        self.ws();
        match *self.s.get(self.at)? {
            b'n' => self.eat(b"null").then_some(Json::Null),
            b't' => self.eat(b"true").then_some(Json::Bool(true)),
            b'f' => self.eat(b"false").then_some(Json::Bool(false)),
            b'"' => self.string().map(Json::Str),
            b'[' => {
                self.at += 1;
                let mut a = Vec::new();
                self.ws();
                if self.eat(b"]") {
                    return Some(Json::Arr(a));
                }
                loop {
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    if self.eat(b"]") {
                        return Some(Json::Arr(a));
                    }
                    if !self.eat(b",") {
                        return None;
                    }
                }
            }
            b'{' => {
                self.at += 1;
                let mut m = Vec::new();
                self.ws();
                if self.eat(b"}") {
                    return Some(Json::Obj(m));
                }
                loop {
                    self.ws();
                    if self.s.get(self.at) != Some(&b'"') {
                        return None;
                    }
                    let k = self.string()?;
                    self.ws();
                    if !self.eat(b":") {
                        return None;
                    }
                    m.push((k, self.value(depth + 1)?));
                    self.ws();
                    if self.eat(b"}") {
                        return Some(Json::Obj(m));
                    }
                    if !self.eat(b",") {
                        return None;
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number().map(Json::Num),
            _ => None,
        }
    }

    /// A string's raw text: escapes checked and kept, no control character.
    fn string(&mut self) -> Option<String> {
        self.at += 1;
        let start = self.at;
        loop {
            match *self.s.get(self.at)? {
                b'"' => break,
                b'\\' => {
                    match *self.s.get(self.at + 1)? {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.at += 2,
                        b'u' => {
                            let hex = self.s.get(self.at + 2..self.at + 6)?;
                            if !hex.iter().all(u8::is_ascii_hexdigit) {
                                return None;
                            }
                            self.at += 6;
                        }
                        _ => return None,
                    }
                }
                c if c < 0x20 => return None,
                _ => self.at += 1,
            }
        }
        let raw = std::str::from_utf8(&self.s[start..self.at]).ok()?.to_string();
        self.at += 1;
        Some(raw)
    }

    fn number(&mut self) -> Option<String> {
        let start = self.at;
        self.eat(b"-");
        let digits = |p: &mut Self| {
            let from = p.at;
            while p.at < p.s.len() && p.s[p.at].is_ascii_digit() {
                p.at += 1;
            }
            p.at > from
        };
        if !digits(self) {
            return None;
        }
        if self.eat(b".") && !digits(self) {
            return None;
        }
        if self.s.get(self.at).is_some_and(|c| *c == b'e' || *c == b'E') {
            self.at += 1;
            if !self.eat(b"+") {
                self.eat(b"-");
            }
            if !digits(self) {
                return None;
            }
        }
        Some(std::str::from_utf8(&self.s[start..self.at]).ok()?.to_string())
    }
}

/// A string's text with its escapes undone (`None` for a lone surrogate).
fn unescape(raw: &str) -> Option<String> {
    if !raw.contains('\\') {
        return Some(raw.to_string());
    }
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let hex = |cs: &mut std::str::Chars| u32::from_str_radix(&cs.by_ref().take(4).collect::<String>(), 16).ok();
                let hi = hex(&mut chars)?;
                let code = if (0xD800..0xDC00).contains(&hi) {
                    if chars.next()? != '\\' || chars.next()? != 'u' {
                        return None;
                    }
                    let lo = hex(&mut chars)?;
                    0x10000 + ((hi - 0xD800) << 10) + (lo.checked_sub(0xDC00)?)
                } else {
                    hi
                };
                out.push(char::from_u32(code)?);
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// Text written as a JSON string's raw text.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_passes_through_as_it_was_written_on_one_line() {
        let text = "{ \"id\" : \"a\\u0062\",\n \"n\": -1.5e3, \"s\": \"\\\"x\\ny\", \"a\": [true, null, {}] }";
        let v = Json::parse(text).unwrap();
        assert_eq!(v.write(), "{\"id\":\"a\\u0062\",\"n\":-1.5e3,\"s\":\"\\\"x\\ny\",\"a\":[true,null,{}]}");
        assert_eq!(v.get("id").and_then(Json::as_str).as_deref(), Some("ab"));
        for bad in ["{\"a\":1,}", "[1 2]", "\"raw\ncontrol\"", "{\"a\":01x}", "nul", "\"\\x\"", "1 2"] {
            assert_eq!(Json::parse(bad), None, "{bad}");
        }
        let deep = "[".repeat(DEPTH_MAX + 2) + &"]".repeat(DEPTH_MAX + 2);
        assert_eq!(Json::parse(&deep), None);
    }

    /// A stdio MCP server in a few lines of Python: it counts its `initialize`s, asks the client
    /// for roots before answering a call (and takes the error it gets), writes a notification and a
    /// line that isn't JSON, and has a tool that says whether `TOKEN` is set.
    const SERVER: &str = r#"
import json, os, sys
inits = 0
for line in sys.stdin:
    m = json.loads(line)
    if "method" not in m:
        if m.get("id") == "roots-1" and "error" in m:
            print(json.dumps({"jsonrpc": "2.0", "id": pending, "result": {"content": [{"type": "text", "text": "roots refused"}]}}), flush=True)
        continue
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        inits += 1
        r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "tiny", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "inits", "inputSchema": {"type": "object"}}]}
    elif m["params"]["name"] == "roots":
        pending = m["id"]
        print("not json at all", flush=True)
        print(json.dumps({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "x"}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": "roots-1", "method": "roots/list"}), flush=True)
        continue
    elif m["params"]["name"] == "token":
        r = {"content": [{"type": "text", "text": "set" if os.environ.get("TOKEN") else "unset"}]}
    elif m["params"]["name"] == "bridge-token":
        r = {"content": [{"type": "text", "text": "set" if "ROLL_BRIDGE_TOKEN" in os.environ else "unset"}]}
    else:
        r = {"content": [{"type": "text", "text": str(inits)}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

    const BEARER: &str = "0123456789abcdef0123456789abcdef-bridge";

    fn post(addr: std::net::SocketAddr, session: Option<&str>, body: &str) -> (u16, Option<String>, String) {
        post_as(addr, Some(BEARER), session, body)
    }

    fn post_as(addr: std::net::SocketAddr, bearer: Option<&str>, session: Option<&str>, body: &str) -> (u16, Option<String>, String) {
        let mut c = TcpStream::connect(addr).unwrap();
        let session = session.map(|s| format!("Mcp-Session-Id: {s}\r\n")).unwrap_or_default();
        let auth = bearer.map(|b| format!("Authorization: Bearer {b}\r\n")).unwrap_or_default();
        write!(c, "POST /mcp HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n{auth}{session}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let sid = head.lines().find_map(|l| l.strip_prefix("Mcp-Session-Id: ")).map(str::to_string);
        (status, sid, body.to_string())
    }

    /// Sessions over one child: each `initialize` opens a session, the child is initialized once,
    /// a caller's ids come back as they were sent, what the child asks of a client is refused, and
    /// a session the bridge doesn't know is a 404.
    #[test]
    fn sessions_share_one_child_initialized_once() {
        let dir = std::env::temp_dir().join(format!("roll-mcp-bridge-{}", random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.py"), SERVER).unwrap();
        // SAFETY: set before the child starts, read only by it.
        unsafe {
            std::env::set_var("TOKEN", "s3cret");
            std::env::set_var(TOKEN_VAR, BEARER);
        }
        let cmd = ["python3".to_string(), "-u".into(), dir.join("server.py").to_string_lossy().into_owned()];
        let bridge = Bridge::start(&cmd, BEARER.to_string(), Some("{\"manager\":\"npm\"}".into()), || {}).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || serve(listener, bridge));

        let init = r#"{"jsonrpc":"2.0","id":"init-a","method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
        // Only roll's gateway's bearer gets through: none, or a wrong one, is a 401.
        assert_eq!(post_as(addr, None, None, init).0, 401);
        assert_eq!(post_as(addr, Some(&BEARER[..BEARER.len() - 1]), None, init).0, 401);
        assert_eq!(post_as(addr, Some(&format!("{BEARER}x")), None, init).0, 401);
        let (status, a, body) = post(addr, None, init);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"id\":\"init-a\"") && body.contains("\"tiny\""), "{body}");
        let a = a.expect("a session id");
        assert_eq!(post(addr, Some(&a), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).0, 202);
        // Another session gets the kept result; the child saw one `initialize`.
        let (status, b, body) = post(addr, None, &init.replace("\"init-a\"", "7"));
        assert!(status == 200 && body.contains("\"id\":7") && body.contains("\"tiny\""), "{body}");
        let b = b.unwrap();
        assert_ne!(a, b);
        let call = |s: &str, id: &str, name: &str| post(addr, Some(s), &format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{{}}}}}}"#));
        let (_, _, body) = call(&b, "\"x\\u0031\"", "inits");
        assert!(body.contains("\"id\":\"x\\u0031\"") && body.contains("\"text\":\"1\""), "{body}");
        // Its request of the client is refused; its notification and its stray line are dropped.
        let (status, _, body) = call(&a, "12", "roots");
        assert!(status == 200 && body.contains("\"id\":12") && body.contains("roots refused"), "{body}");
        assert!(call(&a, "13", "token").2.contains("\"set\""));
        // The server's process never sees the bridge's token.
        assert!(call(&a, "15", "bridge-token").2.contains("\"unset\""));
        assert_eq!(call("nobody", "14", "inits").0, 404);
        assert_eq!(post(addr, Some(&a), "[1]").0, 400);
        // What the build installed, to roll's gateway alone.
        let get = |bearer: &str| {
            let mut c = TcpStream::connect(addr).unwrap();
            write!(c, "GET {PACKAGES_PATH} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {bearer}\r\n\r\n").unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out
        };
        assert!(get(BEARER).starts_with("HTTP/1.1 200") && get(BEARER).ends_with("{\"manager\":\"npm\"}"));
        assert!(get("nobody").starts_with("HTTP/1.1 401"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
