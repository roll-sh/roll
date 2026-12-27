#!/usr/bin/env python3
"""Records what a real MySQL answers to the scenarios of scenarios.txt, as recorded.txt.

    record.py '<mysql client command line>' < scenarios.txt > recorded.txt

Each session is a client of its own. After a step, whatever sessions answered since is written:
`A ok 10:0 20:0` (id:v of the rows), `A error 1213`, or `A waits`. The lines that begin with `|`
are InnoDB's locks (performance_schema.data_locks), for people: the test skips them.
"""
import queue, re, shlex, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor

class Session:
    def __init__(self, cmd):
        self.p = subprocess.Popen(shlex.split(cmd) + ["-N", "-B", "-n", "--force"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
        self.q, self.n, self.waiting = queue.Queue(), 0, False
        threading.Thread(target=lambda: [self.q.put(l.rstrip("\n")) for l in self.p.stdout], daemon=True).start()
        self.lines = []
    def send(self, sql):
        self.n += 1
        self.p.stdin.write(sql + ";\nselect 'END" + str(self.n) + "';\n")
        self.p.stdin.flush()
        self.waiting, self.lines = True, []
    def poll(self, secs):
        end = time.time() + secs
        while self.waiting:
            try: l = self.q.get(timeout=max(end - time.time(), 0.001))
            except queue.Empty: return None
            if l == "END" + str(self.n): self.waiting = False
            else: self.lines.append(l)
        err = [m.group(1) for l in self.lines if (m := re.match(r"ERROR (\d+)", l))]
        return "error " + err[0] if err else " ".join(["ok"] + [l.replace("\t", ":") for l in self.lines])
    def ask(self, sql):
        self.send(sql)
        r = self.poll(20)
        assert r and not r.startswith("error"), (sql, r)
        return self.lines

def where(col, r):
    if r == "..": return "1=1"
    if ".." not in r: return f"{col} = {r}"
    lo, hi = r.split("..")
    out = []
    if lo: out.append(f"{col} > {lo[:-1]}" if lo.endswith("<") else f"{col} >= {lo}")
    if hi: out.append(f"{col} < {hi[1:]}" if hi.startswith("<") else f"{col} <= {hi}")
    return " and ".join(out)

LEVEL = {"rr": "repeatable read", "rc": "read committed", "ru": "read uncommitted", "ser": "serializable"}
COL = {"pk": ("id", "PRIMARY"), "k": ("k", "k"), "u": ("u", "u")}

def sql(t, op):
    w = op.split()
    if w[0] == "begin": return f"set session transaction isolation level {LEVEL[w[1] if len(w) > 1 else 'rr']}; begin"
    if w[0] in ("commit", "rollback"): return w[0]
    if w[0] == "snapshot": return "start transaction with consistent snapshot"
    if w[0] == "save": return "savepoint s"
    if w[0] == "back": return "rollback to savepoint s"
    if w[0] == "timeout": return f"set innodb_lock_wait_timeout = {w[1]}"
    if w[0] in ("insert", "upsert", "replace"):
        kv = dict(x.split("=") for x in w[2:])
        verb = "replace" if w[0] == "replace" else "insert"
        dup = " on duplicate key update v = v + 1" if w[0] == "upsert" else ""
        return f"{verb} into {t} values ({w[1]}, {kv.get('k', w[1])}, {kv.get('u', w[1])}, 0){dup}"
    col, index = COL[w[1]]
    cond = where(col, w[2])
    if "if" in w: cond += " and " + w[w.index("if") + 1].replace("=", " = ")
    if w[0] == "update": return f"update {t} force index ({index}) set v = v + 1 where {cond}"
    if w[0] == "delete": return f"delete {t} from {t} force index ({index}) where {cond}"
    assert w[0] == "read", op
    s = f"select id, v from {t} force index ({index}) where {cond} order by {col}"
    rest = w[3:]
    if "desc" in rest: s += " desc"
    if "limit" in rest: s += " limit " + rest[rest.index("limit") + 1]
    if "s" in rest: s += " for share"
    if "x" in rest: s += " for update"
    if "nowait" in rest: s += " nowait"
    if "skip" in rest: s += " skip locked"
    return s

def settle(ctl, s):
    """Until it has answered, or InnoDB says it waits for a lock."""
    end = time.time() + 20
    while time.time() < end:
        if r := s.poll(0.02): return r
        if s.timeout: continue
        if ctl.ask(f"select count(*) from performance_schema.data_lock_waits where requesting_thread_id = {s.thread}") != ["0"]:
            return s.poll(0.02)
    raise SystemExit("neither answered nor waits")

def scenario(cmd, i, block):
    out, t, ctl = [], f"t{i}", Session(cmd)
    ctl.ask("use locks")
    ctl.ask(f"drop table if exists {t}; create table {t} (id int primary key, k int, u int, v int, key k (k), unique key u (u))")
    ctl.ask(f"insert into {t} values (10,10,10,0),(20,20,20,0),(30,30,30,0)")
    ses, ids = {}, {}
    for line in block.splitlines():
        out.append(line)
        if line.startswith("#"): continue
        who, op = line.split(None, 1)
        if who not in ses:
            s = ses[who] = Session(cmd)
            s.ask("use locks")
            s.thread, s.timeout = s.ask("select ps_current_thread_id()")[0], False
            ids[s.thread] = who
        s = ses[who]
        if s.waiting: raise SystemExit(f"{block}\n{who} still waits at: {line}")
        s.send(sql(t, op))
        r = settle(ctl, s)
        out.append(f"  {who} {r or 'waits'}")
        if op.startswith("timeout"): s.timeout = True
        for n in [n for n in sorted(ses) if n != who] + [who]:
            if ses[n].waiting and (r2 := settle(ctl, ses[n])): out.append(f"  {n} {r2}")
        for l in ctl.ask("select thread_id, index_name, lock_mode, lock_status, ifnull(lock_data, '') from performance_schema.data_locks "
                         f"where object_name = '{t}' and index_name is not null order by 1, 2, 5"):
            a = l.split("\t")
            out.append(f"  | {ids.get(a[0], '?')} {a[1]} {a[2]} {a[3]} {a[4]}")
    for s in [ctl, *ses.values()]: s.p.kill()
    return "\n".join(out) + "\n"

def main():
    cmd = sys.argv[1]
    blocks = [b for b in re.split(r"\n\s*\n", sys.stdin.read().strip()) if b]
    Session(cmd).ask("create database if not exists locks")
    with ThreadPoolExecutor(8) as pool:
        for text in pool.map(lambda b: scenario(cmd, *b), enumerate(blocks)): print(text)
main()
