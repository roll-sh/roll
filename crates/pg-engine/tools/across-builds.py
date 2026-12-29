#!/usr/bin/env python3
"""Stored definitions made by one build and used by the next, over one data directory.

    tools/across-builds.py <roll-engine binary> --maker <the build before> [--cpus <list>] [--workers <n>] [<file.sql>..]

A stored definition keeps the answers to what its names asked when it was made. A build that asks something else of the same text has no
answer, and the definition fails (XX000) or can't be printed: no golden sees that, for one build makes and uses all there is in it.
The maker is the build that real databases were last upgraded by. A commit that changes a question raises DECISIONS_VERSION, or carries
the old answers over.

Each file (by default the goldens that make views, rules, policies, domains or BEGIN ATOMIC bodies) runs with the maker in a database of
its own, without what it drops. Then the maker starts again, and says how every definition prints and what every relation, domain
and CHECK answers, twice: what it says alike is asked of the other build. A text that prints better now differs as well: read it.

Exit status 0: all is as it was; 1: some isn't (`seed 0: ... <n> different` counts them); 2: the run itself went wrong.
"""
import argparse, concurrent.futures, glob, hashlib, os, re, shutil, subprocess as sp, sys, tempfile, time

TOOLS = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
sys.path.insert(0, TOOLS + "/random-queries")
from pgc import Conn

MAKES = re.compile(r"create (or replace )?(temp |recursive |materialized )?(view|domain|policy|rule)|begin atomic", re.I)
# (Left out: what takes definitions away, asks psql for its data, or is the whole server's.)
SKIP = re.compile(r"\s*(drop\s|copy\s|alter system|vacuum|reindex|create (database|tablespace|subscription)|select pg_(terminate|cancel))", re.I)
USERS = "not in ('pg_catalog'::regnamespace, 'information_schema'::regnamespace)"
TEXTS = [
    f"select 'view ' || c.oid::regclass, pg_get_viewdef(c.oid) from pg_class c where relkind in ('v', 'm') and relnamespace {USERS}",
    "select 'rule ' || ev_class::regclass || '.' || rulename, pg_get_ruledef(oid) from pg_rewrite where rulename <> '_RETURN' and oid > 16384",
    "select 'body ' || oid::regprocedure, pg_get_function_sqlbody(oid) from pg_proc where prosqlbody is not null and oid > 16384",
    "select 'argument defaults ' || oid::regprocedure, pg_get_expr(proargdefaults, 0) from pg_proc where proargdefaults is not null and oid > 16384",
    "select 'constraint ' || conrelid::regclass || '/' || contypid::regtype || '.' || conname, pg_get_constraintdef(oid) from pg_constraint where oid > 16384 and contype in ('c', 'x')",
    "select 'default ' || adrelid::regclass || '.' || adnum, pg_get_expr(adbin, adrelid) from pg_attrdef where oid > 16384",
    "select 'default of type ' || oid::regtype, pg_get_expr(typdefaultbin, 0) from pg_type where typdefaultbin is not null and oid > 16384",
    "select 'index ' || indexrelid::regclass, pg_get_indexdef(indexrelid) from pg_index where indexrelid > 16384 and (indexprs is not null or indpred is not null)",
    "select 'policy ' || polrelid::regclass || '.' || polname, coalesce(pg_get_expr(polqual, polrelid), '') || ' / ' || coalesce(pg_get_expr(polwithcheck, polrelid), '') from pg_policy",
    "select 'trigger ' || tgrelid::regclass || '.' || tgname, pg_get_triggerdef(oid) from pg_trigger where tgqual is not null",
    "select 'statistics ' || stxname, pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxexprs is not null",
    "select 'partition key ' || partrelid::regclass, pg_get_partkeydef(partrelid) from pg_partitioned_table where partexprs is not null",
]
USES = [
    f"select 'rows of ' || c.oid::regclass, 'select * from ' || c.oid::regclass from pg_class c where relkind in ('v', 'm', 'r', 'p') and relnamespace {USERS}",
    "select 'a null of ' || oid::regtype, 'select null::' || oid::regtype from pg_type where typtype = 'd' and oid > 16384",
    "select 'a value of ' || oid::regtype, 'select 1::' || oid::regtype from pg_type where typtype = 'd' and oid > 16384",
    "select 'rows against ' || conrelid::regclass || '.' || conname, 'select count(*) from ' || conrelid::regclass || ' where (' || pg_get_expr(conbin, conrelid) || ') is false' from pg_constraint where contype = 'c' and conrelid <> 0 and oid > 16384",
    f"select 'an INSERT into ' || c.oid::regclass, 'explain (costs off) insert into ' || c.oid::regclass || ' default values' from pg_class c where relkind in ('r', 'p', 'v') and relnamespace {USERS}",
]


def statements(text):
    """The statements of a file as it is sent, one after another (psql's own lines left out)."""
    out, cur, quote = [], "", None
    for line in text.split("\n"):
        if not cur.strip() and (not line.strip() or line.startswith(("--", "\\"))):
            continue
        cur += line + "\n"
        for m in re.finditer(r"\$[a-z_]*\$", line):
            quote = m[0] if quote is None else None if quote == m[0] else quote
        atomic = re.search(r"begin atomic", cur, re.I) and not re.search(r"\bend\s*;\s*$", cur, re.I)
        if quote is None and re.search(r";\s*(--.*)?$", line) and not atomic:
            out.append(cur.strip())
            cur = ""
    return out + ([cur.strip()] if cur.strip() else [])


class NotRun(Exception):
    pass


class Server:
    """A build over the directory; it is there once the port is this process's."""

    def __init__(self, engine, data, port, cpus):
        with open(data + ".log", "ab") as log:
            self.p = sp.Popen(["taskset", "-c", cpus, os.path.abspath(engine), "--data", data, "--listen", f"127.0.0.1:{port}", "--no-sync", "--cache-mb", "256", "-c", "autovacuum=off"], stdout=log, stderr=log)
        for _ in range(1200):
            if self.p.poll() is not None:
                break
            try:
                Conn(port, timeout=5).s.close()
                if self.p.poll() is None:
                    return
            except Exception:
                time.sleep(0.1)
        self.stop()
        raise NotRun(f"{engine} didn't start: {open(data + '.log', errors='replace').read()[-600:]}")

    def stop(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(60)
            except sp.TimeoutExpired:
                self.p.kill()
                self.p.wait()


def connect(port, db):
    c = Conn(port, db, timeout=40)
    c.simple("set statement_timeout = '4s'")
    return c


def make(port, db, path):
    c = Conn(port)
    c.simple(f"create database {db}")
    c.s.close()
    c = connect(port, db)
    for s in statements(open(path, errors="replace").read()):
        if SKIP.match(s):
            continue
        try:
            c.simple(s)
        except Exception:
            c = connect(port, db)
    c.s.close()


def look(port, db):
    """What there is in the database, and what it says: {what: (`text`, ..) or (`rows`, ..) or (`error`, ..)}."""
    out, c = {}, connect(port, db)

    def ask(sql):
        nonlocal c
        try:
            return c.simple(sql)[-1]
        except Exception as e:
            c = connect(port, db)
            return ("ERROR", [], "lost", type(e).__name__)

    for sql in TEXTS + USES:
        _, rows, code, msg = ask(sql)
        if code:
            out[sql[:60]] = ("error", code, msg)
            continue
        for name, x in rows:
            if x is None:
                continue
            if sql in TEXTS:
                out[name] = ("text", x)
                continue
            _, got, code, msg = ask(x)
            out[name] = ("error", code, msg) if code else ("rows", len(got), hashlib.md5(repr(sorted(map(repr, got))).encode()).hexdigest()[:12])
    c.s.close()
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("engine")
    p.add_argument("--maker", required=True)
    p.add_argument("--cpus", default="0-5,18-23")
    p.add_argument("--workers", type=int, default=8)
    p.add_argument("files", nargs="*")
    a = p.parse_args()
    files = a.files or [f for f in sorted(glob.glob(TOOLS + "/../tests/sql/*.sql")) if MAKES.search(open(f, errors="replace").read())]
    dbs = {f"ab{i}": f for i, f in enumerate(files)}
    port = int(sp.run((TOOLS + "/ports.sh", "take", str(os.getpid()), "1"), capture_output=True, text=True).stdout.strip().split(",")[0])
    work, server = tempfile.mkdtemp(prefix="across-builds."), None
    data = work + "/data"
    try:
        with concurrent.futures.ThreadPoolExecutor(a.workers) as x:
            server = Server(a.maker, data, port, a.cpus)
            list(x.map(lambda d: make(port, d, dbs[d]), dbs))
            server.stop()
            # (Started again: what a restart changes isn't the other build's.)
            server = Server(a.maker, data, port, a.cpus)
            was, again = (dict(zip(dbs, x.map(lambda d: look(port, d), dbs))) for _ in range(2))
            server.stop()
            server = Server(a.engine, data, port, a.cpus)
            now = dict(zip(dbs, x.map(lambda d: look(port, d), dbs)))
        asked = bad = 0
        for d, path in dbs.items():
            for name, said in was[d].items():
                if again[d].get(name) != said or said[1] == "lost":
                    continue
                asked += 1
                if now[d].get(name) != said:
                    bad += 1
                    print(f"{os.path.basename(path)}: {name}\n  was {str(said[1:])[:400]}\n  is  {str((now[d].get(name) or ('', 'not there'))[1:])[:400]}")
        print(f"seed 0: {len(files)} files, {asked} asked, {bad} different")
        return 2 if not asked else 1 if bad else 0
    except NotRun as e:
        print(e)
        return 2
    finally:
        if server:
            server.stop()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
