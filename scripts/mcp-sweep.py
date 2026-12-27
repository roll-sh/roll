#!/usr/bin/env python3
"""Every MCP tool a fresh rolld lists, called through /v1/mcp as an agent would (scripts/test-mcp-sweep.sh
starts the rolld). It first makes fixtures with the write tools (a workspace project, a bucket, a
stream, NoSQL and Redis databases, a search cluster and index, a Postgres project, a queue, an apps
service, a roll code repo, a tasks message, a token), then calls each read-only tool with ids from
them (a stand-in that doesn't exist for what none made), then, with --writes, each write tool with values made from its schema (non-destructive first).

A failure is a mapping bug: a 5xx, an argument the route rejects (unknown, missing or of another type),
or an empty 404 (no route answers the path). "Not found" for a missing resource, a refusal about a
made-up value and a product that's off are fine.

Every answer must also fit the output schema its tool publishes (crates/roll-mcp/src/output-schemas.json);
with --record FILE, the answers are kept there for scripts/mcp_output_schemas.py to widen them.
With --report FILE, every call's time and, for a refusal, the text the model reads go there (a gap
review: slow tools and confusing errors).

    mcp-sweep.py <api> <operator token file> [--writes] [-v] [--tool NAME] [--record FILE] [--report FILE]
"""
import importlib.util, json, os, re, sys, time, urllib.error, urllib.request

# Loaded by path: `python3 -I` leaves this directory off the import path.
_spec = importlib.util.spec_from_file_location("mcp_output_schemas", os.path.join(os.path.dirname(os.path.abspath(__file__)), "mcp_output_schemas.py"))
schemas_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(schemas_mod)
try:
    published = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", schemas_mod.SCHEMAS)))
except FileNotFoundError:
    published = {}
record = sys.argv[sys.argv.index("--record") + 1] if "--record" in sys.argv else None
samples, unfit = {}, []
links = {}  # a dashboard link a tool answered (MCP's resource_link) -> the tool
report = sys.argv[sys.argv.index("--report") + 1] if "--report" in sys.argv else None
calls = []

api, tok = sys.argv[1], open(sys.argv[2]).read().strip()
only = sys.argv[sys.argv.index("--tool") + 1] if "--tool" in sys.argv else None
n = 0


def rpc(method, params, token=None):
    global n
    n += 1
    # As a 2025-11-25 client sends it (a current client): answers about one resource link its page.
    req = urllib.request.Request(f"{api}/v1/mcp", data=json.dumps({"jsonrpc": "2.0", "id": n, "method": method, "params": params}).encode(),
                                 headers={"authorization": f"Bearer {token or tok}", "content-type": "application/json", "accept": "application/json", "mcp-protocol-version": "2025-11-25"})
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=60) as r:
        out = json.load(r)
    if report and method == "tools/call":
        res = out.get("result") if isinstance(out, dict) else None
        entry = {"tool": params.get("name"), "args": params.get("arguments", {}), "ms": round((time.monotonic() - t0) * 1000), "member": bool(token)}
        if not isinstance(res, dict):
            entry["rpc_error"] = out.get("error")
        elif res.get("isError"):
            sc = res.get("structuredContent")
            entry["status"] = sc.get("http_status") if isinstance(sc, dict) else None
            entry["text"] = " ".join(c.get("text", "") for c in res.get("content", []))[:600]
        calls.append(entry)
    # What a tool answers, against the output schema it publishes (and kept, with --record).
    res = out.get("result") if isinstance(out, dict) else None
    if method == "tools/call" and isinstance(res, dict) and not res.get("isError"):
        for c in res.get("content", []):
            if c.get("type") == "resource_link":
                links.setdefault(c.get("uri", ""), params.get("name"))
    if method == "tools/call" and isinstance(res, dict) and not res.get("isError") and isinstance(res.get("structuredContent"), dict):
        name, sc = params.get("name", ""), res["structuredContent"]
        if name in published:
            bad = schemas_mod.check(sc, published[name])
            if bad and len(unfit) < 50:
                unfit.append(f"{name}: {bad} (its outputSchema; rerun with --record if the new shape is right)")
        if record and len(samples.setdefault(name, [])) < 8:
            words = sorted({v for v in params.get("arguments", {}).values() if isinstance(v, str)})
            samples[name].append({"answer": sc, "words": words})
    return out


def timed_out(e):
    """Whether a call failed only for taking longer than `rpc` waits, as on a busy machine. Anything
    else (a cut or refused connection, an HTTP error, an answer that isn't JSON) is a failure."""
    return isinstance(e, TimeoutError) or isinstance(getattr(e, "reason", None), TimeoutError)


listed = rpc("tools/list", {})["result"]
tools = listed["tools"]
# What a client takes in before it does anything (docs/mcp.md, "Toolsets"): the tools and their size.
print(f"tools/list: {len(tools)} tools, {len(json.dumps(listed)) // 1024} KB")
if "-v" in sys.argv:
    with urllib.request.urlopen(urllib.request.Request(f"{api}/v1/mcp/toolsets", headers={"authorization": f"Bearer {tok}"}), timeout=30) as r:
        costs = json.load(r)
        print("toolsets:", json.dumps(costs["products"])[:1500])
        print("areas:", ", ".join(f"{a['toolset']} {a['tools']} tools ~{a['context_tokens']} tokens" for a in costs.get("areas", [])))
reads = [t for t in tools if t.get("annotations", {}).get("readOnlyHint") and (only is None or t["name"] == only)]
FAIL_WORDS = ("unknown argument", "is required", "can't be empty", "no route", "method not allowed", "invalid type", "missing field", "unknown field",
              "Invalid URL: Cannot parse")  # a path segment of a type the route doesn't take


def items_of(sc):
    if isinstance(sc, dict):
        for k in ("items", "projects", "databases", "buckets", "clusters", "services", "streams", "remotes", "previews"):
            if isinstance(sc.get(k), list):
                return sc[k]
    return sc if isinstance(sc, list) else []


def judge(name, res):
    if "error" in res:
        return f"RPC {json.dumps(res['error'])[:200]}"
    r = res["result"]
    if not r.get("isError"):
        return None
    sc = r.get("structuredContent") or {}
    status = sc.get("http_status") if isinstance(sc, dict) else None
    text = json.dumps(sc) + " ".join(c.get("text", "") for c in r.get("content", []))
    if status and status >= 500:
        return f"{status}: {text[:200]}"
    if any(w in text for w in FAIL_WORDS):
        return f"{status}: {text[:200]}"
    # A path no route answers is an empty 404; a missing resource names itself.
    if status == 404 and not (isinstance(sc, dict) and any(isinstance(v, str) and v.strip() for k, v in sc.items() if k != "http_status")):
        return f"404 with no message (no such route?): {text[:200]}"
    return None  # 404, 403 (a product's own rule), 409, 400 about the resource: fine for a fresh rolld


# Fixtures, made with the write tools a person's agent would use, so tools that need an id have one.
# Every credential the fixtures are answered with (a token's secret, a database's or cluster's
# password, a connection string's): no read tool may show one to a token that can't reveal.
SECRET_KEYS = {"password", "secret", "token", "secret_access_key", "api_key", "connection_string", "connection_uri", "dsn"}
secrets = {tok}
origin = {}  # a credential's value -> where it was seen (a key path, never printed with the value)
def collect(v, at="", where=""):
    if isinstance(v, dict):
        for k, x in v.items():
            if isinstance(x, str) and k in SECRET_KEYS and len(x) >= 10:
                secrets.add(x)
                origin.setdefault(x, f"{where} {at}.{k}")
            collect(x, f"{at}.{k}", where)
    elif isinstance(v, list):
        for x in v:
            collect(x, f"{at}[]", where)
    elif isinstance(v, str) and "://" in v:
        userinfo = v.split("://", 1)[1].split("/", 1)[0].rsplit("@", 1)
        if len(userinfo) == 2 and ":" in userinfo[0] and len(userinfo[0].split(":", 1)[1]) >= 10:
            pw = userinfo[0].split(":", 1)[1]
            secrets.add(pw)
            origin.setdefault(pw, f"{where} {at} (a URL's password)")
def call(name, args):
    r = rpc("tools/call", {"name": name, "arguments": args}).get("result", {})
    if not r.get("isError"):
        collect(r.get("structuredContent"), "", name)
    return None if r.get("isError") else r.get("structuredContent")
made = {}
for name, args in [("workspace_create_project", {"name": "sweep"}), ("storage_create_bucket", {"name": "sweep-bkt"}), ("streams_create", {"name": "sweep"}),
                   ("nosql_create_database", {"name": "sweep"}), ("redis_create_database", {"name": "sweep"}), ("search_create_cluster", {"name": "sweep"}),
                   ("postgres_create_project", {"name": "sweep"}), ("queues_create_vhost", {"name": "sweep"}),
                   ("sqlite_create_database", {"name": "sweep"}), ("mysql_create_database", {"name": "sweep"})]:
    made[name] = call(name, args)
    print(("made " if made[name] is not None else "could not make ") + name)
def by_name(list_tool, args, name):
    for it in items_of(call(list_tool, args)):
        if isinstance(it, dict) and it.get("name") == name:
            return it
ws = (made.get("workspace_create_project") or by_name("workspace_list_projects", {}, "sweep") or {}).get("id")
pgp = made.get("postgres_create_project") or by_name("postgres_list_projects", {}, "sweep") or {}
pg = pgp.get("id") or (pgp.get("project") or {}).get("id")
full = call("postgres_get_project", {"project": pg}) if pg else None
# A branch's primary endpoint (`branches[].endpoint`; no compute runs without Docker, but its reads answer).
ep = next(((b.get("endpoint") or {}).get("id") for b in ((full or {}).get("branches") or []) if isinstance(b, dict) and isinstance(b.get("endpoint"), dict)), None)
br = next((b.get("id") for b in ((full or {}).get("branches") or []) if isinstance(b, dict)), None)
# A token to look at (its secret is never printed).
tok_req = urllib.request.Request(f"{api}/v1/access/tokens", data=json.dumps({"name": "sweep", "rules": [{"product": "storage", "resources": "*", "actions": {"read": "allow"}}]}).encode(),
                                 headers={"authorization": f"Bearer {tok}", "content-type": "application/json"})
try:
    with urllib.request.urlopen(tok_req, timeout=30) as r:
        grant = json.load(r).get("grant", {}).get("id")
except Exception:
    grant = None
call("search_create_index", {"cluster": "sweep", "index": "sweep-idx"})
call("streams_create_topic", {"stream": "sweep", "name": "t1"})
call("streams_reset_group", {"stream": "sweep", "group": "g1", "topic": "t1", "to": "earliest"})  # committed offsets make a group
call("queues_declare_queue", {"vhost": "sweep", "name": "q1"})
seen = {("storage", "bucket"): "sweep-bkt", ("streams", "stream"): "sweep", ("streams", "topic"): "t1", ("streams", "group"): "g1", ("nosql", "database"): "sweep",
        ("redis", "database"): "sweep", ("search", "cluster"): "sweep", ("search", "index"): "sweep-idx", ("queues", "vhost"): "sweep",
        ("queues", "queue"): "q1", ("secrets", "env"): "development", ("apps", "env"): "production"}
if ws:
    for k in [("workspace", "id"), ("secrets", "project"), ("apps", "project"), ("previews", "project"), ("access", "project")]:
        seen[k] = ws
if pg:
    seen[("postgres", "project")] = pg
if ep:
    seen[("postgres", "endpoint")] = ep
if br:
    seen[("postgres", "branch")] = br
if grant:
    seen[("access", "id")] = grant
# roll sqlite and roll mysql: a table with a row in each, through their own tools.
for prod in ("sqlite", "mysql"):
    db = (made.get(f"{prod}_create_database") or {}).get("id")
    if db:
        seen[(prod, "database")] = db
        call(f"{prod}_execute", {"database": db, "statements": [{"sql": "create table sweep (a int primary key)"}, {"sql": "insert into sweep values (1)"}]})
def rest(method, path, body):
    req = urllib.request.Request(f"{api}{path}", method=method, data=json.dumps(body).encode(), headers={"authorization": f"Bearer {tok}", "content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            answer = json.load(r)
            collect(answer, "", f"{method} {path}")
            return answer
    except urllib.error.HTTPError as e:
        # A fixture that isn't made leaves its tools on stand-ins: say why (an id or a message, never a secret).
        print(f"fixture {method} {path}: {e.code} {e.read()[:200].decode(errors='replace')}")
        return None
    except Exception as e:
        print(f"fixture {method} {path}: {e}")
        return None
# roll code: an owner and a repo (code's and agents' tools name them).
rest("POST", "/v1/code/owners", {"name": "sweep"})
repo_made = rest("POST", "/v1/code/repos", {"owner": "sweep", "name": "app"}) is not None or call("code_list_repos", {}) is not None
# A first commit on the repo's main, pushed over git as a person would (the token in git's
# environment, never its command line).
if repo_made:
    import os, subprocess, tempfile
    with tempfile.TemporaryDirectory() as d:
        env = dict(os.environ, GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="http.extraHeader", GIT_CONFIG_VALUE_0=f"Authorization: Bearer {tok}",
                   GIT_AUTHOR_NAME="sweep", GIT_AUTHOR_EMAIL="sweep@example.invalid", GIT_COMMITTER_NAME="sweep", GIT_COMMITTER_EMAIL="sweep@example.invalid", GIT_TERMINAL_PROMPT="0")
        open(os.path.join(d, "README.md"), "w").write("sweep\n")
        for cmd in (["git", "init", "-q", "-b", "main"], ["git", "add", "README.md"], ["git", "commit", "-q", "-m", "sweep"], ["git", "push", "-q", f"{api}/git/sweep/app.git", "main"]):
            r = subprocess.run(cmd, cwd=d, env=env, capture_output=True, text=True, timeout=60)
            if r.returncode != 0:
                print(f"fixture {' '.join(cmd[:2])}: {r.stderr.strip()[:200]}")
                break
# previews: the repo on the workspace project's canvas, then a preview of it (its deploy needs
# Docker and fails, but the preview and its reads answer).
pv_id = None
if repo_made and ws:
    rest("PUT", f"/v1/workspace/projects/{ws}/resources/repo/sweep%2Fapp", {"x": 0, "y": 0})
    rest("PUT", f"/v1/previews/projects/{ws}/settings", {"enabled": True})
    pv = rest("POST", "/v1/previews", {"project": ws, "repo": "sweep/app", "branch": "main"}) or {}
    pv_id = pv.get("id") or (pv.get("preview") or {}).get("id")
# tasks: a message (its delivery to an address that never resolves fails, which is fine).
msg = call("tasks_publish", {"url": "https://example.invalid/sweep", "body": "{}"}) or {}
msg_id = msg.get("id") or (msg.get("ids") or [None])[0] or msg.get("message_id")
# And an event, which the tasks.event feed must read back from its start (in order, with its seq).
sent_event = call("tasks_send_event", {"name": "sweep.ping", "data": {"from": "sweep"}}) or {}
svc = None
if ws:
    sv = call("apps_create_service", {"project": ws, "name": "sweep", "source": {"kind": "upload"}}) or by_name("apps_list_services", {}, "sweep") or {}
    svc = sv.get("id") or (sv.get("service") or {}).get("id")
if svc:
    seen[("apps", "service")] = svc
print(f"fixtures: service {bool(svc)}, workspace {bool(ws)}, postgres {bool(pg)}, endpoint {bool(ep)}, branch {bool(br)}, token {bool(grant)}")
if repo_made:
    for k in [("code", "repo"), ("workspace", "repo")]:
        seen[k] = "sweep/app"
    seen[("agents", "owner")] = "sweep"
    seen[("code", "owner")] = "sweep"
    # A work item for `search` to find and `fetch` to read.
    wi = rest("POST", "/v1/code/repos/sweep/app/work", {"title": "sweep work item", "body": "made by the sweep"})
    if wi and wi.get("id"):
        seen[("code", "id")] = wi["id"]
if msg_id:
    seen[("tasks", "id")] = msg_id
if pv_id:
    seen[("previews", "id")] = pv_id
print(f"fixtures: repo {repo_made}, tasks message {bool(msg_id)}, preview {bool(pv_id)}")

# Values for arguments no fixture names: the repo's one file and its branch, a query, a statement,
# a route to check; for an id nothing made, one that doesn't exist. A route that's there answers
# "not found" with a message; a path no route answers is an empty 404, which fails. Tools called
# with one are counted apart, so they read as mapping checks, not as answers.
VALUES = {"path": "README.md", "query": "sweep", "base": "main", "head": "main", "sql": "select 1", "text": "hello sweep",
          "method": "GET", "key": "sweep.txt", "host": "sweep.example.invalid", "repo": "sweep/app", "name": "SWEEP", "reason": "sweep", "trace": "0" * 32}
BY_PRODUCT = {("access", "path"): "/v1/storage/buckets", ("access", "product"): "storage", ("access", "action"): "read",
              ("secrets", "from"): "development", ("secrets", "key"): "SWEEP", ("secrets", "to"): "production", ("apps", "from"): "development"}
def stand_in(t, prod, a):
    s = t["inputSchema"].get("properties", {}).get(a, {})
    ty = s.get("type")
    if s.get("enum"):
        return s["enum"][0]
    if ty in ("integer", "number"):
        return 1
    if ty == "boolean":
        return False
    if ty == "array":
        return ["sweep"] if (s.get("items") or {}).get("type") == "string" else []
    if ty == "object":
        return {}
    return BY_PRODUCT.get((prod, a)) or VALUES.get(a) or f"sweep-none-{a}"

fails, ran, stood_in = [], 0, []
# Two passes: tools without required arguments first (their answers give ids), then the others.
for pass_ in (0, 1):
    for t in reads:
        req = t["inputSchema"].get("required", []) or t.get("_meta", {}).get("roll/one_of", [])[:1]  # one of some arguments: the first
        if (pass_ == 0) != (not req):
            continue
        args = {}
        prod = t.get("_meta", {}).get("roll/product", "")
        if req:
            args = {a: seen[(prod, a)] if (prod, a) in seen else stand_in(t, prod, a) for a in req}
            missing = [a for a in req if (prod, a) not in seen]
            if missing:
                stood_in.append(f"{t['name']} ({', '.join(f'{a}={json.dumps(args[a])}' for a in missing)})")
        res = rpc("tools/call", {"name": t["name"], "arguments": args})
        ran += 1
        if req and stood_in and stood_in[-1].startswith(t["name"] + " "):
            sc = res.get("result", {}).get("structuredContent")
            stood_in[-1] += f" -> {sc.get('http_status', 200) if isinstance(sc, dict) and res['result'].get('isError') else 200}: {json.dumps(sc)[:120] if res.get('result', {}).get('isError') else 'ok'}"
        bad = judge(t["name"], res)
        # A Postgres tool whose SQL is its own (no sql argument) failing with a class-42 error
        # (syntax, an unknown column, function or table) is the tool's SQL that's wrong: a 400
        # would otherwise pass as a fresh rolld's.
        if not bad and t.get("_meta", {}).get("roll/product") == "postgres" and "sql" not in t["inputSchema"].get("properties", {}) and res.get("result", {}).get("isError"):
            text = json.dumps(res["result"].get("structuredContent")) + " ".join(c.get("text", "") for c in res["result"].get("content", []))
            # (pg_stat_statements is made once by the caller, as postgres_slow_queries says.)
            if re.search(r"\b42[0-9A-Z]{3}: ", text) and "pg_stat_statements" not in text:
                bad = f"its own SQL fails: {text[:200]}"
        if bad:
            fails.append(f"{t['name']} {json.dumps(args)}: {bad}")
        else:
            for it in items_of(res.get("result", {}).get("structuredContent")):
                if isinstance(it, dict) and isinstance(it.get("id"), str):
                    prod = t.get("_meta", {}).get("roll/product", "")
                    key = {"postgres": "project", "redis": "database", "nosql": "database", "search": "cluster", "streams": "stream", "apps": "service", "previews": "id", "workspace": "id", "secrets": "project"}.get(prod)
                    if key and (prod, key) not in seen and t["name"].split("_")[1:2] == ["list"]:
                        seen[(prod, key)] = it["id"]
print(f"{len(reads)} read-only tools, {ran} called ({len(stood_in)} with a stand-in for what no fixture made), {len(fails)} failed")

# Leaks: every read tool that isn't a reveal, called by a token that may read everything and
# reveal nothing. Any credential the fixtures made, or anything shaped like a roll token or a
# private key, in its answer is a read showing what only reveal may (a missing `.reveals` field in
# the catalogue, or a product answering more than its row says). The values are never printed.
import re
reader = (rest("POST", "/v1/access/tokens", {"name": "sweep-reader", "rules": [{"product": "*", "resources": "*", "actions": {"read": "allow"}}]}) or {}).get("token")
SHAPES = [("a roll token", re.compile(r"\brl[a-z]{1,2}_[a-z2-7]{40}\b")), ("a private key", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"))]
leaks, checked, shown = [], 0, 0
if reader:
    secrets.discard(reader)
    for t in reads:
        prod = t.get("_meta", {}).get("roll/product", "")
        req = t["inputSchema"].get("required", []) or t.get("_meta", {}).get("roll/one_of", [])[:1]  # one of some arguments: the first
        if any((prod, a) not in seen for a in req):
            continue
        args = {a: seen[(prod, a)] for a in req}
        reveal = "reveal" in (t.get("_meta", {}).get("roll/actions") or [])
        # The operator first: what this tool shows to someone who may see everything.
        as_operator = json.dumps(rpc("tools/call", {"name": t["name"], "arguments": args}))
        known = [x for x in secrets if x != tok and x in as_operator]
        shown += bool(known)
        if reveal:
            continue  # a reveal tool shows credentials by design; the reader is refused it
        text = json.dumps(rpc("tools/call", {"name": t["name"], "arguments": args}, token=reader))
        checked += 1
        why = next((f"a credential the operator sees here too ({len(x)} characters, from {origin.get(x, '?').strip()})" for x in secrets if x in text), None)
        why = why or next((kind for kind, rx in SHAPES if rx.search(text)), None)
        if why:
            leaks.append(f"{t['name']}: {why}")
        if "-v" in sys.argv and known:
            print(f"redacted for the reader: {t['name']} ({len(known)} credential(s) the operator sees)")
if "-v" in sys.argv:
    for x, w in origin.items():
        print(f"credential from {w.strip()} ({len(x)} characters)")
print(f"leaks: {checked} read tools called as a reader that can't reveal, {len(secrets)} known credentials, {shown} tools showed the operator one, {len(leaks)} showed the reader one")
for l in leaks:
    print("LEAK", l)
if reader and shown == 0:
    leaks.append("no tool showed even the operator a known credential: the check sees nothing (are the fixtures' secrets collected?)")

# A member's own client (docs/mcp.md, "A person's own connection"): a person signed in by email
# code, a viewer in the sweep's project, with a token that names every action. Their client lists
# a member product's tools as their role allows (within their session, as the gate decides calls),
# so none it lists is refused by their role, and a write their role can't make isn't listed.
import os, glob, time
def http(method, path, body=None, headers=None):
    req = urllib.request.Request(f"{api}{path}", data=json.dumps(body).encode() if body is not None else None, method=method,
                                 headers={"content-type": "application/json", **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else None), r.headers
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw), e.headers
        except ValueError:
            return e.code, raw.decode(errors="replace"), e.headers
member_fails = []
outbox = os.environ.get("MCP_SWEEP_OUTBOX")
def member_token(email="viewer@example.com", role="viewer", rules=None, name="sweep-viewer"):
    op = {"authorization": f"Bearer {tok}"}
    s, inv, _ = http("POST", "/v1/accounts/invites", {"email": email}, op)
    if s >= 300:
        return f"inviting a person: {s} {inv}"
    s, start, _ = http("POST", "/v1/accounts/email/start", {"email": email, "invite": inv["token"]})
    if s >= 300:
        return f"starting a sign-in: {s} {start}"
    code = None
    for _ in range(100):
        for f in glob.glob(os.path.join(outbox, "*")):
            try:
                mail = json.load(open(f))
            except (ValueError, OSError):
                continue
            subject = mail.get("subject", "")
            if "sign-in code" in subject and email in (mail.get("to") if isinstance(mail.get("to"), list) else [mail.get("to")]):
                code = subject[:6]
        if code:
            break
        time.sleep(0.1)
    if not code:
        return "no sign-in mail in the outbox"
    s, _, h = http("POST", "/v1/accounts/email/verify", {"challenge": start["challenge"], "code": code})
    if s != 200:
        return f"verifying the code: {s}"
    cookie = h.get("set-cookie", "").split(";")[0]
    s, session, _ = http("GET", "/v1/accounts/session", headers={"cookie": cookie})
    me = {"cookie": cookie, "origin": api, "x-roll-csrf": (session or {}).get("csrf", "")}
    s, pinv, _ = http("POST", f"/v1/workspace/projects/{ws}/invites", {"email": email, "role": role}, op)
    if s >= 300:
        return f"inviting them to the project: {s} {pinv}"
    s, acc, _ = http("POST", f"/v1/workspace/invites/{pinv['url'].split('token=')[1]}/accept", None, me)
    if s >= 300:
        return f"accepting: {s} {acc}"
    every = [{"product": "*", "resources": "*", "actions": {a: "allow" for a in ("read", "write", "delete", "reveal", "deploy", "admin")}}]
    s, made, _ = http("POST", "/v1/access/tokens", {"name": name, "rules": rules or every}, me)
    if s >= 300:
        return f"minting their token: {s} {made}"
    secrets.discard(made["token"])
    made["session"] = me
    return made
viewer = member_token() if outbox and ws else "no outbox or project"
if isinstance(viewer, dict):
    vt = viewer["token"]
    vtools = rpc("tools/list", {}, token=vt).get("result", {}).get("tools", [])
    names = {t["name"] for t in vtools}
    if "secrets_list" not in names or names & {"secrets_set", "secrets_get_values"}:
        member_fails.append(f"a viewer's client should list secrets_list and not secrets_set or secrets_get_values: {sorted(n for n in names if n.startswith('secrets_'))[:20]}")
    called = 0
    for t in vtools:
        prod = t.get("_meta", {}).get("roll/product", "")
        if prod not in ("secrets", "previews", "workspace", "search") or not t.get("annotations", {}).get("readOnlyHint"):
            continue
        req = t["inputSchema"].get("required", []) or t.get("_meta", {}).get("roll/one_of", [])[:1]  # one of some arguments: the first
        args = {a: seen[(prod, a)] if (prod, a) in seen else stand_in(t, prod, a) for a in req}
        res = rpc("tools/call", {"name": t["name"], "arguments": args}, token=vt).get("result", {})
        called += 1
        text = json.dumps(res.get("structuredContent")) + " ".join(c.get("text", "") for c in res.get("content", []))
        if res.get("isError") and ("your role in project" in text or "your roles can't" in text):
            member_fails.append(f"{t['name']} is listed for a viewer but refused by their role: {text[:160]}")
    print(f"member: a viewer's client lists {len(vtools)} tools; {called} read tools of member products called, {len(member_fails)} refused by the role that listed them")
else:
    member_fails.append(f"the member pass couldn't start: {viewer}")

# A person's own search flow (docs/search/README.md, Next item 26): a person signed in, an
# admin of the sweep's project (a developer writes search only in the environments their role
# reaches, and a new cluster names none), with a token scoped to search alone (read and write), makes a
# cluster in the project, an index, bulk-indexes, refreshes and finds the document, all through
# /v1/mcp as their agent would; a read-only token of theirs is refused the bulk.
def search_flow():
    rw = [{"product": "search", "resources": "*", "actions": {"read": "allow", "write": "allow"}}]
    dev = member_token("searcher@example.com", "admin", rw, "sweep-search-dev")
    if not isinstance(dev, dict):
        return [f"the person couldn't start: {dev}"]
    dt, out = dev["token"], []
    def dcall(name, args, token=dt):
        res = rpc("tools/call", {"name": name, "arguments": args}, token=token).get("result", {})
        return res, json.dumps(res.get("structuredContent")) + " ".join(c.get("text", "") for c in res.get("content", []))
    steps = [("search_create_cluster", {"name": "sweep-dev", "workspace_project": ws}), ("search_create_index", {"cluster": "sweep-dev", "index": "notes"}),
             ("search_bulk", {"cluster": "sweep-dev", "index": "notes", "ndjson": '{"index":{"_id":"n1"}}\n{"title":"rolling search from an agent"}\n'}),
             ("search_refresh", {"cluster": "sweep-dev", "index": "notes"})]
    for name, args in steps:
        res, text = dcall(name, args)
        if res.get("isError"):
            return out + [f"{name} as the person's search token: {text[:200]}"]
    res, text = dcall("search_query", {"cluster": "sweep-dev", "index": "notes", "query": {"match": {"title": "agent"}}})
    if res.get("isError") or '"n1"' not in text:
        out.append(f"search_query didn't find what the person indexed: {text[:200]}")
    s, ro, _ = http("POST", "/v1/access/tokens", {"name": "sweep-search-ro", "rules": [{"product": "search", "resources": "*", "actions": {"read": "allow"}}]}, dev["session"])
    if s >= 300:
        return out + [f"minting the person's read-only token: {s} {ro}"]
    secrets.discard(ro["token"])
    res, text = dcall("search_bulk", {"cluster": "sweep-dev", "index": "notes", "ndjson": '{"index":{"_id":"n2"}}\n{"title":"not allowed"}\n'}, token=ro["token"])
    if not res.get("isError"):
        out.append("a read-only search token's bulk went through")
    res, text = dcall("search_query", {"cluster": "sweep-dev", "index": "notes", "query": {"match_all": {}}}, token=ro["token"])
    if res.get("isError") or '"n2"' in text:
        out.append(f"the read-only token should read the index, without n2: {text[:200]}")
    # Evaluating relevance is a read: the read-only token scores a configuration on judged queries.
    judged = [{"query": "agent", "ratings": [{"_id": "n1", "rating": 3}]}]
    res, text = dcall("search_evaluate", {"cluster": "sweep-dev", "index": "notes", "judgments": judged, "configurations": [{"name": "title", "request": {"query": {"match": {"title": "{{query}}"}}}}]}, token=ro["token"])
    if res.get("isError") or '"score": 1.0' not in text:
        out.append(f"search_evaluate as the read-only token should score 1.0: {text[:200]}")
    # Kept: the sweep reads back every link a tool answered (search_create_cluster's too), and its
    # rolld is thrown away at the end.
    print("member: a person's search flow ok" if not out else f"member: a person's search flow: {len(out)} problems")
    return out
if outbox and ws:
    member_fails += [f"search flow: {f}" for f in search_flow()]
for f in member_fails:
    print("MFAIL", f)
fails += [f"leak {l}" for l in leaks]
fails += [f"member {f}" for f in member_fails]

# Choices: a tool called without an id it needs, by a client that fills in forms (2026-07-28 with
# form elicitation), answers a form whose choices are what the connection may read
# (`roll_mcp::ask`). For every kind of id the fixtures made, the form must offer the fixture's,
# or the kind is below with why it has none: a list answer of another shape offers nothing
# without failing anything, and a new kind of id with no choices fails here until it has some.
NO_CHOICES = {("postgres", "endpoint"): "an endpoint sits inside its branch, and no tool lists every project's",
              ("code", "id"): "fetch's id is a search result's (a query first), not a list to pick from"}
# Where a name means different things by tool, the one the fixture's id is: tasks' `id` is a
# message's in the fixture (a run's, a schedule's… by their own tools' routes).
CHOICE_TOOL = {("tasks", "id"): "tasks_get_message"}
def form_call(name, args):
    global n
    n += 1
    meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": {"name": "sweep", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}}}
    body = {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": name, "arguments": args, "_meta": meta}}
    h = {"authorization": f"Bearer {tok}", "content-type": "application/json", "accept": "application/json", "mcp-protocol-version": "2026-07-28", "mcp-method": "tools/call", "mcp-name": name}
    # 2026-07-28's x-mcp-header (SEP-2243): the arguments roll marks are mirrored into headers.
    for param, header in (("project", "Project"), ("env", "Environment"), ("service", "Service")):
        if isinstance(args.get(param), str):
            h[f"mcp-param-{header.lower()}"] = args[param] if args[param].isascii() and args[param] == args[param].strip() else "=?base64?" + __import__("base64").b64encode(args[param].encode()).decode() + "?="
    req = urllib.request.Request(f"{api}/v1/mcp", data=json.dumps(body).encode(), headers=h)
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)
offered, no_form = 0, []
for (prod, param), value in sorted(seen.items()):
    if (prod, param) in NO_CHOICES:
        continue
    tool = next((t for t in reads if t.get("_meta", {}).get("roll/product") == prod and param in t["inputSchema"].get("required", [])
                 and all((prod, a) in seen for a in t["inputSchema"]["required"]) and t["name"] == CHOICE_TOOL.get((prod, param), t["name"])), None)
    if tool is None:
        continue
    args = {a: seen[(prod, a)] for a in tool["inputSchema"]["required"] if a != param}
    r = form_call(tool["name"], args).get("result", {})
    field = (r.get("inputRequests", {}).get(f"missing:{param}", {}).get("params", {}).get("requestedSchema", {}).get("properties", {}).get("value", {}))
    if r.get("resultType") != "input_required" or not field:
        no_form.append(f"{prod} {param} ({tool['name']} answered {r.get('resultType')}: {json.dumps(r.get('structuredContent'))[:120]})")
    elif value not in field.get("enum", [value] if "description" in field else []):
        no_form.append(f"{prod} {param} ({tool['name']}'s form offers {json.dumps(field.get('enum'))[:160]}, not the fixture's {value})")
    else:
        offered += 1
        if "-v" in sys.argv:
            print(f"choices: {prod} {param} from {tool['name']}: {json.dumps(field.get('enum'))[:160]}")
print(f"choices: {offered} kinds of id offered as a form's choices, {len(NO_CHOICES)} with none by design, {len(no_form)} missing")
fails += [f"choices {c}" for c in no_form]

# Fixed sets (`Ty::Choice`): a required one left out, once nothing else is missing, is asked for in a
# form that offers exactly the tool's set. The other arguments are the fixtures' or stand-ins:
# nothing runs while the choice is missing (without the form the call is refused), so writes are in.
asked, no_ask = 0, []
for t in tools:
    props, req = t["inputSchema"].get("properties", {}), t["inputSchema"].get("required", [])
    prod = t.get("_meta", {}).get("roll/product", "")
    picks = [p for p in req if props.get(p, {}).get("enum")]
    others = [p for p in req if p not in picks]
    if not picks:
        continue
    param = picks[0]
    args = {a: seen[(prod, a)] if (prod, a) in seen else stand_in(t, prod, a) for a in others} | {c: props[c]["enum"][0] for c in picks[1:]}
    r = form_call(t["name"], args).get("result", {})
    field = r.get("inputRequests", {}).get(f"missing:{param}", {}).get("params", {}).get("requestedSchema", {}).get("properties", {}).get("value", {})
    if r.get("resultType") != "input_required" or field.get("enum") != props[param]["enum"]:
        no_ask.append(f"{t['name']} {param}: {r.get('resultType')} {json.dumps(field)[:120]}")
    else:
        asked += 1
if not asked:
    no_ask.append("no tool takes a required choice: the pass checks nothing")
print(f"choice forms: {asked} tools ask for a missing choice with its set, {len(no_ask)} don't")
fails += [f"choice form {c}" for c in no_ask]

# Dashboard links (`find::page_link`): each one a tool answered reads back, pasted into roll_find, as
# a resource of the connection's; and the tools that made the fixtures answered some.
bad_links = []
for uri, tool in sorted(links.items())[:40]:
    r = rpc("tools/call", {"name": "roll_find", "arguments": {"query": uri}}).get("result", {})
    if r.get("isError"):
        bad_links.append(f"{tool}'s link {uri} doesn't read back: {' '.join(c.get('text', '') for c in r.get('content', []))[:160]}")
if not links:
    bad_links.append("no tool answered a dashboard link (resource_link): is the protocol version sent, the dashboard's address set?")
print(f"links: {len(links)} dashboard links answered, {len(bad_links)} that don't read back")
fails += [f"link {b}" for b in bad_links]

# The rest of what a client reads: every prompt (its arguments from the fixtures), every resource
# listed, a project's page, every skill. An error is a failure: they're all read-only.
surface = []
PROMPT_ARGS = {"project": seen.get(("workspace", "id")), "service": seen.get(("apps", "service")), "env": "production", "branch": seen.get(("postgres", "branch")),
               "preview": seen.get(("previews", "id")), "vhost": seen.get(("queues", "vhost")), "queue": seen.get(("queues", "queue")),
               "stream": seen.get(("streams", "stream")), "group": seen.get(("streams", "group"))}
for p in rpc("prompts/list", {}).get("result", {}).get("prompts", []):
    args = {a["name"]: (seen.get(("postgres", "project")) if a["name"] == "project" and "Postgres" in a.get("description", "") else PROMPT_ARGS.get(a["name"]) or "sweep")
            for a in p.get("arguments", [])}
    surface.append((f"prompt {p['name']}", rpc("prompts/get", {"name": p["name"], "arguments": args})))
    # Each argument a fixture made completes to it (the others as context, as a client sends them).
    for a in p.get("arguments", []):
        want = args[a["name"]]
        if a["name"] not in PROMPT_ARGS or want in (None, "sweep"):
            continue
        r = rpc("completion/complete", {"ref": {"type": "ref/prompt", "name": p["name"]}, "argument": {"name": a["name"], "value": ""},
                                        "context": {"arguments": {k: v for k, v in args.items() if k != a["name"]}}})
        got = r.get("result", {}).get("completion", {}).get("values", [])
        surface.append((f"completion {p['name']} {a['name']}", r if want in got else {"error": f"offers {got[:5]}, not the fixture's {want}"}))
uris = [r["uri"] for r in rpc("resources/list", {}).get("result", {}).get("resources", [])]
if seen.get(("workspace", "id")):
    uris.append(f"roll://projects/{seen[('workspace', 'id')]}")
if repo_made:
    uris.append("roll://code/sweep/app/README.md")  # a roll code file, read through code_read_file
for uri in uris:
    r = rpc("resources/read", {"uri": uri})
    if uri.startswith("roll://code/") and "error" not in r and "sweep" not in json.dumps(r.get("result", {})):
        r = {"error": f"a code file's resource doesn't hold the file: {json.dumps(r)[:200]}"}
    surface.append((f"resource {uri}", r))
for sk in rpc("skills/list", {}).get("result", {}).get("skills", []):
    surface.append((f"skill {sk.get('uri') or sk.get('name')}", rpc("skills/get", {"uri": sk.get("uri", "")})))
bad = [f"{what}: {json.dumps(r.get('error'))[:200]}" for what, r in surface if "error" in r]
print(f"surfaces: {len(surface)} prompts, completions, resources and skills read, {len(bad)} failed")
fails += bad
# MCP Events (poll mode, 2026-07-28): every type listed, polled from now, from its cursor, and from
# the feed's start, through the real feed routes.
def modern(method, params):
    global n
    n += 1
    params = dict(params, _meta={"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": {"name": "sweep", "version": "1"},
                                 "io.modelcontextprotocol/clientCapabilities": {"extensions": {"io.modelcontextprotocol/events": {}}}})
    h = {"authorization": f"Bearer {tok}", "content-type": "application/json", "accept": "application/json", "mcp-protocol-version": "2026-07-28", "mcp-method": method}
    if "name" in params:
        h["mcp-name"] = params["name"]
    req = urllib.request.Request(f"{api}/v1/mcp", data=json.dumps({"jsonrpc": "2.0", "id": n, "method": method, "params": params}).encode(), headers=h)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        return {"error": {"http": e.code, "body": e.read().decode(errors="replace")[:200]}}
types = modern("events/list", {}).get("result", {}).get("events", [])
ebad, seen_events = [], 0
# A feed's path arguments (a repo's owner and name, a project) come from the fixtures above.
feed_args = {"owner": "sweep", "repo": "app", "project": seen.get(("secrets", "project"), ws)}
for t in types:
    args = {k: feed_args.get(k) for k in t.get("inputSchema", {}).get("required", [])}
    poll = {"name": t["name"], **({"arguments": args} if args else {})}
    first = modern("events/poll", dict(poll, cursor=None))
    later = modern("events/poll", dict(poll, cursor=first.get("result", {}).get("cursor")))
    start = modern("events/poll", dict(poll, cursor="a1:0", maxEvents=20))
    for what, r in (("from now", first), ("from its cursor", later), ("from the start", start)):
        if "error" in r or not isinstance(r.get("result", {}).get("cursor"), str):
            ebad.append(f"events/poll {t['name']} {what}: {json.dumps(r.get('error') or r.get('result'))[:200]}")
    got = start.get("result", {}).get("events", [])
    seen_events += len(got)
    # A feed the fixtures wrote to reads that event back, as its route answers it.
    if t["name"] == "tasks.event" and sent_event and not any(e.get("data", {}).get("name") == "sweep.ping" and isinstance(e.get("data", {}).get("seq"), int) for e in got):
        ebad.append(f"events/poll tasks.event from the start: the fixtures' sweep.ping isn't there with its seq: {json.dumps(got)[:300]}")
print(f"events: {len(types)} types polled, {seen_events} events read from the start, {len(ebad)} failed")
fails += ebad
if not types:
    fails.append("events/list listed no event types for the operator")
def journey_ship_from_github():
    """A bot's playbook end to end (docs/code/bots.md §7.8, "Playbooks"): ship_from_github's steps
    read as a bot reads them (roll_find_tools with its name), then its chain on this rolld, every
    product on: a project, Redis, Postgres when this rolld can make one, a service from an image
    linked to them (roll writes the connection strings into it), apps_link again as for a service
    that exists, a deploy (nothing is live yet) and its wait. Each tool it calls must be one the
    playbook names, and no answer after the creates may hold a credential the databases were made
    with (the creates' own answers do, which the playbook tells the bot never to repeat). A call
    that times out under load is SLOW, as in the writes pass, never an abort of the sweep."""
    jfails, jslow = [], []
    def call_once(name, args):
        try:
            return rpc("tools/call", {"name": name, "arguments": args}).get("result", {})
        except Exception as e:
            (jslow if timed_out(e) else jfails).append(f"journey ship_from_github: {name}: {e}")
            return None
    def done():
        for f in jslow:
            print("SLOW", f)
        print(f"journey ship_from_github: {len(answers)} calls, {len(jslow)} timed out, {len(jfails)} failed")
        return jfails
    answers = []
    steps = call_once("roll_find_tools", {"workflow": "ship_from_github", "arguments": {}})
    if steps is None:
        return done()
    text = " ".join(c.get("text", "") for c in steps.get("content", []))
    if steps.get("isError") or "apps_link" not in text:
        return [f"journey ship_from_github: roll_find_tools didn't answer its steps: {text[:200]}"]
    def step(name, args, named=True):
        if named and not re.search(rf"\b{name}\b", text):
            jfails.append(f"journey ship_from_github calls {name}, which its playbook doesn't name")
        r = call_once(name, args)
        if r is None:
            return None
        answers.append((name, json.dumps(r)))
        if r.get("isError"):
            jfails.append(f"journey ship_from_github: {name} {json.dumps(args)[:160]}: {json.dumps(r.get('structuredContent'))[:240]}")
            return None
        collect(r.get("structuredContent"), "", name)
        return r.get("structuredContent") or {}
    made_with = set(secrets)
    proj = step("workspace_create_project", {"name": "journey"}) or {}
    pid = proj.get("id")
    if not pid:
        return done()
    # Postgres is optional (still being built, and its computes need Docker): its step runs, and
    # the chain goes on without it when this rolld can't make one, as the playbook says.
    pr = call_once("postgres_create_project", {"name": "journey", "workspace_project": pid}) or {"isError": True}
    answers.append(("postgres_create_project", json.dumps(pr)))
    pgm = None if pr.get("isError") else (pr.get("structuredContent") or {})
    if pgm is None:
        print(f"journey ship_from_github: no Postgres here, going on without it ({json.dumps(pr.get('structuredContent'))[:160]})")
    else:
        collect(pgm, "", "postgres_create_project")
    rd = step("redis_create_database", {"name": "journey", "workspace_project": pid})
    pg_id = (pgm or {}).get("id") or ((pgm or {}).get("project") or {}).get("id")
    rd_id = (rd or {}).get("id") or ((rd or {}).get("database") or {}).get("id")
    links = [{"kind": "redis", "ref": rd_id}] + ([{"kind": "postgres", "ref": pg_id}] if pg_id else [])
    # (The playbook is for Postgres and Redis. That a service links to these two as well is seen here along the way.)
    for prod in ("sqlite", "mysql"):
        db = step(f"{prod}_create_database", {"name": "journey", "workspace_project": pid}, named=False)
        links.append({"kind": prod, "ref": (db or {}).get("id"), "prefix": f"{prod.upper()}_"})
    sv = step("apps_create_service", {"project": pid, "name": "journey", "source": {"kind": "image", "image": "registry.invalid/journey:1"}, "links": links}) or {}
    sid = sv.get("id") or (sv.get("service") or {}).get("id")
    if not sid:
        return done()
    # As for a service that exists: link again (a PUT: the same link), then redeploy for it.
    step("apps_link", {"service": sid, "kind": "redis", "ref": rd_id})
    listed = step("apps_list_links", {"service": sid})
    kinds = {l.get("kind") for l in items_of(listed) + ((listed or {}).get("links") or [] if isinstance(listed, dict) else []) if isinstance(l, dict)}
    for want in {l["kind"] for l in links}:
        if listed is not None and want not in kinds:
            jfails.append(f"journey ship_from_github: the service isn't linked to its {want} ({json.dumps(listed)[:200]})")
    # The made-up image never goes live, so this is the playbook's "nothing is live yet" case: a
    # deploy, not a redeploy (which answers 409 not_deployed).
    dep = step("apps_deploy", {"service": sid, "env": "production", "image": "registry.invalid/journey:2", "message": "journey"}) or {}
    dep_id = dep.get("id") or (dep.get("deploy") or {}).get("id")
    if not dep_id and not jslow:
        jfails.append(f"journey ship_from_github: apps_deploy answered no deploy id: {json.dumps(dep)[:200]}")
    else:
        # A client without MCP tasks gets the status now. The image doesn't exist, so the deploy
        # fails in time; the playbook's own step is the call, not its outcome.
        step("apps_wait_deploy", {"service": sid, "env": "production", "deploy": dep_id})
    step("apps_get_environment", {"service": sid, "env": "production"})
    # Every credential seen since the databases were made: none in any answer of the journey's.
    for value in secrets - made_with:
        for name, a in answers:
            if value in a and not name.endswith("_create_project") and not name.endswith("_create_database"):
                jfails.append(f"journey ship_from_github: {name}'s answer holds a credential ({origin.get(value, '?')})")
    return done()


if "--writes" in sys.argv:
    # A run of one tool (--tool) is about that tool, not a playbook.
    if only is None:
        fails += journey_ship_from_github()
    def fake(name, schema, prod):
        if (prod, name) in seen:
            return seen[(prod, name)]
        ty = schema.get("type")
        if ty == "integer" or ty == "number":
            return 1
        if ty == "boolean":
            return False
        if ty == "object":
            return {}
        if ty == "array":
            return []
        if any(w in name for w in ("url", "endpoint", "webhook", "target")):
            return "https://example.invalid/sweep"
        return f"sweep-{name}"
    # Arguments a tool can't require because only some of another's values need them, which its
    # default does: a notification's url (a webhook's; email, PagerDuty and Opsgenie take none), a
    # drain's (a bucket drain takes none), a service's source (a template, MySQL, MongoDB or RabbitMQ, brings its own).
    REQUIRED_BY_DEFAULT = {"apps_add_notification": ["url"], "apps_add_drain": ["url"], "apps_create_service": ["source"], "code_create_repo": ["owner"], "apps_update_template_query": ["name"], "secrets_update_transit_key": ["min_decrypt_version"]}
    writes = [t for t in tools if not t.get("annotations", {}).get("readOnlyHint") and "wait" not in t["name"] and (only is None or t["name"] == only)]
    writes.sort(key=lambda t: bool(t.get("annotations", {}).get("destructiveHint")))
    wran, wfails, wslow = 0, [], []
    for t in writes:
        prod = t.get("_meta", {}).get("roll/product", "")
        props = t["inputSchema"].get("properties", {})
        args = {a: fake(a, props.get(a, {}), prod) for a in t["inputSchema"].get("required", []) + REQUIRED_BY_DEFAULT.get(t["name"], [])}
        try:
            res = rpc("tools/call", {"name": t["name"], "arguments": args})
        except Exception as e:
            (wslow if timed_out(e) else wfails).append(f"{t['name']}: {e}")
            if isinstance(getattr(e, "reason", None), ConnectionRefusedError):
                break  # rolld is gone: every call after it would say the same
            continue
        wran += 1
        bad = judge(t["name"], res)
        # A field missing inside an object the sweep made up ({}) is about the made-up value.
        if bad and "missing field" in bad and any(v == {} for v in args.values()):
            bad = None
        if bad:
            wfails.append(f"{t['name']} {json.dumps(args)[:160]}: {bad}")
    print(f"{len(writes)} write tools, {wran} called, {len(wslow)} timed out, {len(wfails)} failed")
    for f in wfails:
        print("WFAIL", f)
    for f in wslow:
        print("SLOW", f)
    fails += wfails
if report:
    with open(report, "w") as f:
        json.dump(calls, f)
    print(f"reported {len(calls)} calls in {report}")
if record:
    with open(record, "w") as f:
        json.dump(samples, f)
    print(f"recorded answers of {len(samples)} tools in {record}")
fails += unfit
for f in fails:
    print("FAIL", f)
if "-v" in sys.argv:
    for s in stood_in:
        print("stand-in", s)
sys.exit(1 if fails else 0)
