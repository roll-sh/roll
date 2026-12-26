#!/usr/bin/env python3
"""Records what a real MySQL answers to the scenarios of scenarios.txt, as recorded.txt.

    record.py '<mysql client command line>' < scenarios.txt > recorded.txt

Each session is a client of its own. After a step, whatever sessions answered since is written:
`A ok 10:0 20:0` (id:v of the rows), `A error 1213`, or `A waits`. The lines that begin with `|`
are InnoDB's locks (performance_schema.data_locks), for people: the test skips them.
"""
import queue, re, shlex, subprocess, sys, threading, time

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

def main():
    cmd = sys.argv[1]
    ctl = Session(cmd)
    ctl.ask("create database if not exists locks; use locks")
    ctl.ask("set session transaction isolation level read uncommitted")
    blocks = [b for b in re.split(r"\n\s*\n", sys.stdin.read()) if any(l and l[0] != "#" for l in b.splitlines())]
    for i, block in enumerate(blocks):
        t = f"t{i}"
        ctl.ask(f"drop table if exists {t}; create table {t} (id int primary key, k int, u int, v int, key k (k), unique key u (u))")
        ctl.ask(f"insert into {t} values (10,10,10,0),(20,20,20,0),(30,30,30,0)")
        ses, ids = {}, {}
        for line in block.splitlines():
            if line.startswith("#"):
                print(line)
                continue
            who, op = line.split(None, 1)
            if who not in ses:
                ses[who] = Session(cmd)
                ses[who].ask("use locks")
                ids[ses[who].ask("select ps_current_thread_id()")[0]] = who
            print(line)
            if ses[who].waiting: raise SystemExit(f"{block}\n{who} still waits at: {line}")
            ses[who].send(sql(t, op))
            r = ses[who].poll(1.9 if "timeout" in block else 0.25)
            said = set()
            print(f"  {who} {r or 'waits'}")
            if r: said.add(who)
            time.sleep(0.03)
            for n in sorted(ses):
                if n != who and ses[n].waiting and (r2 := ses[n].poll(0.2)): print(f"  {n} {r2}"); said.add(n)
            if who not in said and (r2 := ses[who].poll(0.05)): print(f"  {who} {r2}")
            for l in ctl.ask("select thread_id, ifnull(index_name, 'table'), lock_mode, lock_status, ifnull(lock_data, '') "
                             "from performance_schema.data_locks where object_name = '" + t + "' and index_name is not null order by 1, 2, 5"):
                a = l.split("\t")
                print(f"  | {ids.get(a[0], '?')} {a[1]} {a[2]} {a[3]} {a[4]}")
        print()
        for s in ses.values(): s.p.kill()
        sys.stdout.flush()
main()
