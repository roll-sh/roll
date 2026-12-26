#!/usr/bin/env python3
"""Sessions beside each other on PostgreSQL 18.6 and an engine: random schedules, statement by statement.

    run.py <engine port> <area> <first seed> <seconds> <out.jsonl> [<group letters>] [<isolation level>]
    run.py <engine port> again <area> <seed> <n> [<group letters>] [<isolation level>]      one schedule, both transcripts

18.6 answers on port RANDOM_QUERIES_PG; both take postgres without a password. Areas:
  ddl      two or three sessions, each with statements of any kind (statements.py's ANY) in transactions and savepoints
  beside   one or two sessions of DDL beside sessions that only change and read rows, some by statements prepared before
  rights   the same, but the DDL is about rights: grants, policies, owners, views' and functions' rights, beside sessions that
           read and write under a role, by kept plans, cursors, views and functions with their owner's rights
  keptrights  the same statements over and over beside such DDL and DDL on other objects: plans kept too long (keptrights.py)
  unique   eight sessions take and give up a few unique values on the engine alone (unique.py)
  writers  writers of every kind at full speed beside a session of DDL that checks what it made, on the engine alone (writers.py)
  parsed   statements by the extended protocol beside open DDL on what they read (parsed.py)
  indexes  index scans of every method beside writers and under older snapshots, against sequential scans, on the engine alone (indexes.py)
  rebuilds  CREATE INDEX and REINDEX CONCURRENTLY beside writers: every index against its table after each, on the engine alone (rebuilds.py)

A step is sent and the schedule goes on when every session has answered or waits for a lock, so both servers see one
order. Compared: each answer, who waits and who goes on when, then the catalogs, the rows, and writes to every table.
What differs is run again, and counts as `flaky` when it is then the same. Buckets in <out.jsonl>:
  diverge   another answer, or another order of waiting        damage   catalogs, indexes or constraints that are broken
  state     the same answers, another state after              hang     a session that never answers, or a lost connection
"""
import collections, json, os, random, re, sys, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from check import E, look, use
from conn import Conn
import keptrights
import parsed
from statements import BY, PREPARED, parts

PG = int(os.environ.get("RANDOM_QUERIES_PG", 0))
GROUPS = {"ddl": "tttppix", "beside": "mu", "rights": "w", "keptrights": "w", "parsed": "w"}
KEPT = {x for l in PREPARED.values() for x in l}


def base(port, tag):
    """The database every schedule starts from a copy of."""
    name, c = f"sb_{tag}", Conn(port)
    if not c.q(f"SELECT 1 FROM pg_database WHERE datname = '{name}'"):
        for r in ("rvo", "rvp", "rvu"):
            c.q(f"CREATE ROLE {r}")  # (Another shard may have made it.)
        c.q(f"CREATE DATABASE {name}_new", 60)
        d = Conn(port, name + "_new")
        for l in open(HERE + "/setup.sql"):
            r = d.q(l, 30)
            if E(r) and not l.startswith("CREATE ROLE"):
                sys.exit(f"setup on {port}: {l[:90]} {r}")
        d.q("GRANT ALL ON u, uk, m, uv, mr TO rvu")
        for q in keptrights.SETUP + parsed.SETUP:
            r = d.q(q, 30)
            if E(r):
                sys.exit(f"setup on {port}: {q[:90]} {r}")
        d.close()
        time.sleep(.3)
        r = c.q(f"ALTER DATABASE {name}_new RENAME TO {name}", 30)
        if E(r):
            sys.exit(f"setup on {port}: {r}")
    c.close()
    return name


def fresh(ctl, db, tmpl, roles=False):
    for _ in range(200):
        ctl.q(f"DROP DATABASE IF EXISTS {db} WITH (FORCE)", 30)
        r = ctl.q(f"CREATE DATABASE {db} TEMPLATE {tmpl}", 30)
        if not E(r):
            c = Conn(ctl.port, db)
            c.q("SELECT setval('sq_id_seq',2)")
            for q in keptrights.ROLES if roles else ():
                c.q(q)
            c.close()
            return
        time.sleep(.02)
    raise RuntimeError(f"no database: {r}")


def plan_ddl(R, group, iso):
    P = []
    for i in range(R.choice([2, 2, 3])):
        q, pick = [], lambda j: parts(R.choice(BY["any"][group]), i * 3 + j % 3 + 1)
        if R.random() < .9:
            q.append("BEGIN" + (iso or ("" if R.random() < .88 else R.choice([" ISOLATION LEVEL REPEATABLE READ", " ISOLATION LEVEL SERIALIZABLE"]))))
            if R.random() < .75:
                q.append(f"COMMENT ON TABLE first{i + 1} IS 'x'" if R.random() < .7 else f"CREATE TABLE mine{i + 1}(z int)")
            for j in range(R.randint(1, 4)):
                st, x = pick(j), R.random()
                if x < .2:
                    st = [f"SAVEPOINT p{j}", *st, f"{'ROLLBACK TO' if x < .12 else 'RELEASE'} p{j}"]
                q += st
            x = R.random()
            q += ["COMMIT"] if x < .82 else ["ROLLBACK"] if x < .93 else ["COMMIT AND CHAIN", f"COMMENT ON TABLE first{i + 1} IS 'y'", *pick(2), "COMMIT"]
        else:
            for j in range(R.randint(1, 3)):
                q += pick(j)
        P.append(q)
    return P, []


def plan_beside(R, group, iso):
    P, nd = [], 1 if R.random() < .8 else 2
    for i in range(nd):
        tx, q = R.random() < .8, []
        for j in range(R.randint(1, 3)):
            st = parts(R.choice(BY["ddl"][group]), i * 3 + j + 1)
            if tx:
                st = [x for x in st if not x.startswith("VACUUM")]
                if R.random() < .12:
                    st = [f"SAVEPOINT d{j}", *st, f"ROLLBACK TO d{j}"]
            q += st
        P.append(["BEGIN", *q, "COMMIT" if R.random() < .85 else "ROLLBACK"] if tx else q)
    first = []
    for i in range(nd, nd + R.choice([1, 2, 2]) if nd == 1 else 3):
        q = list(PREPARED.get(group, [])) if R.random() < .7 else []
        first += [i] * len(q)  # (Prepared before anything else.)
        tx = R.random() < .7
        if tx:
            q.append("BEGIN" + (iso or ("" if R.random() < .65 else R.choice([" ISOLATION LEVEL REPEATABLE READ", " ISOLATION LEVEL SERIALIZABLE"]))))
        for j in range(R.randint(1, 4)):
            st = parts(R.choice(BY["changes"][group]), i * 3 + j % 3 + 1)
            if tx and R.random() < .2:
                st = [f"SAVEPOINT p{j}", *st, R.choice(["ROLLBACK TO", "RELEASE"]) + f" p{j}"]
            q += st
        if tx:
            q.append("COMMIT" if R.random() < .9 else "ROLLBACK")
        P.append(q)
    return P, first


def plan(area, seed, n, groups, iso):
    """Each session's statements, and the order the sessions get their turns in."""
    R = random.Random(f"{area}-{seed}-{n}")
    if area == "parsed":
        return parsed.plan(R, iso)
    if area == "keptrights":
        return keptrights.plan(R, BY["ddl"]["w"], iso)
    P, first = (plan_ddl if area == "ddl" else plan_beside)(R, R.choice(groups), iso)
    return P, first + [R.randrange(len(P)) for _ in range(sum(map(len, P)) * 2)]


def norm(r):
    """An answer without what differs by server: long numbers (oids) and the order of rows."""
    if r is None:
        return "HANG"
    x = [re.sub(r"(?<!ERR )\b\d{5,}\b", "N", l) for l in r]
    return " ; ".join(sorted(l for l in x if not l.startswith((". ", "ERR"))) + [l for l in x if l.startswith((". ", "ERR"))]) or "ok"


def calmed(x):
    """A line of the state after, without differences that are accepted (None: left out)."""
    if re.search(r"^u INSERT INTO .*(violates partition constraint|moving row to another partition)|^c\d+ (pg_temp|pg_toast_temp)|\|dropped\|", x):
        return None
    x = re.sub(r'\{([^{}"]*=[^{}"]*)\}', lambda m: "{" + ",".join(sorted(m[1].split(","))) + "}", x)
    return re.sub(r"\|TRIGGER( DEFERRABLE INITIALLY DEFERRED)?$", "|NULL", x)


class Stuck(Exception):
    pass


def run(port, db, tmpl, P, order, ev, check=True):
    """Runs a schedule; `ev` gets (session, statement, answer | 'waits'). Returns the state after and what is broken (`check`)."""
    ctl = Conn(port)
    fresh(ctl, db, tmpl, any("PREPARE ks" in q or " ks" in q or "kr" in q or "far" in q for p in P for q in p))
    C, W, k = [Conn(port, db) for _ in P], Conn(port, db), len(P)
    pid = [c.q("SELECT pg_backend_pid()")[0] for c in C]
    for c in C:
        c.q("SET deadlock_timeout = '300ms'")
    Q, wait = [list(p) for p in P], {}

    def settle(first):
        """Until every session has answered or is seen waiting for a lock twice in a row."""
        at, calm, t0 = len(ev), 0, time.time()
        while wait and calm < 2:
            for i in sorted(wait, key=lambda x: x != first):
                r = C[i].wait(.004 if i == first else .001)
                if r is not None:
                    ev.append((i, wait.pop(i), norm(r)))
                    calm = 0
                    break
            else:
                b = W.q("SELECT " + ",".join(f"cardinality(pg_blocking_pids({pid[i]}))>0" for i in sorted(wait)), 20)
                calm = calm + 1 if b and set(b[0].split("|")) == {"t"} else 0
                time.sleep(.004)
                if time.time() - t0 > 25:
                    raise Stuck(f"no answer and no lock waited for: {sorted(wait.items())}")
        for i in sorted(wait):
            if (i, wait[i], "waits") not in ev[-40:]:
                ev.append((i, wait[i], "waits"))
        ev[at:] = sorted(ev[at:], key=lambda e: (e[0], e[2] == "waits", e[1]))

    try:
        turns, idle, t0 = list(order), 0, time.time()
        while any(Q) or wait:
            i = turns.pop(0) if turns else idle % k
            idle += 1
            if Q[i] and i not in wait:
                q = Q[i].pop(0)
                C[i].send(q)
                wait[i] = q
                settle(i)
            elif not turns and wait and all(j in wait or not Q[j] for j in range(k)):
                if not check and not any(Q):  # (A schedule cut short: whoever waits now waits for what was cut.)
                    time.sleep(.4)
                    settle(-1)
                    return [], []
                time.sleep(.05)  # Only the deadlock check can move them.
                settle(-1)
                if time.time() - t0 > 60:
                    raise Stuck(f"waits for ever: {sorted(wait.items())}")
        for c in C:
            c.close()
        if not check:
            return [], []
        st, bad = look(W)
        u = use(W)
        bad += [x for x in u if re.search(r"ERR (XX|42(?!8C9|5|P))", x)]
        return sorted(y for y in (calmed(norm([x])) for x in st + u) if y), bad
    finally:
        for c in [*C, W, ctl]:
            c.close()


def both(port, tag, P, order, check=True):
    """((events, state, broken, failure) of 18.6, the same of the engine)."""
    out = {}

    def go(p):
        ev = []
        try:
            out[p] = (ev, *run(p, f"s_{tag}", f"sb_{tag}", P, order, ev, check), None)
        except Exception as e:
            out[p] = (ev, None, [], repr(e)[:600])

    ts = [threading.Thread(target=go, args=(p,)) for p in (PG, port)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    return out[PG], out[port]


def verdict(pg, en):
    """(bucket or None, what and where)."""
    (a, sa, ba, fa), (b, sb, bb, fb) = pg, en
    if fa:
        return "oracle", fa
    if fb:
        return "hang", (fb, b[-1:])
    bad = [x for x in bb if x not in ba]
    at = next((i for i in range(max(len(a), len(b))) if a[i:i + 1] != b[i:i + 1]), None)
    if bad:
        return "damage", (bad[:4], None if at is None else (at, a[at:at + 1], b[at:at + 1]))
    if at is not None:
        return "diverge", (at, a[at:at + 2], b[at:at + 2])
    if sa != sb:
        return "state", ([x for x in sa if x not in sb][:6], [x for x in sb if x not in sa][:6])
    return None, None


def show(ev):
    return "\n".join(f"     s{i} {q[:200]:90} -> {r[:260]}" for i, q, r in ev)


def main():
    a = sys.argv[1:]
    if len(a) >= 5 and a[1] == "again":
        port, area, seed, n = int(a[0]), a[2], int(a[3]), int(a[4])
        tag = f"again{port}"
        for p in (PG, port):
            base(p, tag)
        P, o = plan(area, seed, n, a[5] if len(a) > 5 else GROUPS[area], a[6] if len(a) > 6 else "")
        pg, en = both(port, tag, P, o)
        print(verdict(pg, en), "18.6", show(pg[0]), "engine", show(en[0]), sep="\n")
        return
    if len(a) < 5 or a[1] not in ("ddl", "beside", "rights", "keptrights", "parsed", "unique", "writers", "indexes", "rebuilds") or not PG:
        sys.exit(__doc__)
    port, area, seed, secs, path = int(a[0]), a[1], int(a[2]), float(a[3]), a[4]
    if area == "unique":
        import unique
        return unique.main(port, seed, secs, path, *a[5:6])  # (Of the tables t, d, x, p only these.)
    if area == "writers":
        import writers
        return writers.main(port, seed, secs, path)
    if area == "indexes":
        import indexes
        return indexes.main(port, seed, secs, path)
    if area == "rebuilds":
        import rebuilds
        return rebuilds.main(port, seed, secs, path)
    groups, iso = a[5] if len(a) > 5 else GROUPS[area], a[6] if len(a) > 6 else ""
    for p in (PG, port):
        base(p, port)
    end, n, cnt = time.time() + secs, 0, collections.Counter()
    with open(path, "a") as f:
        while time.time() < end:
            n += 1
            P, o = plan(area, seed, n, groups, iso)
            cnt["queries"] += sum(map(len, P))
            cnt["schedules"] += 1
            full = area not in ("keptrights", "parsed") or n % 10 == 0  # (There the answers are the test, and the state after costs most of the time.)
            pg, en = both(port, port, P, o, full)
            k, w = verdict(pg, en)
            if k and k != "oracle":
                pg2, en2 = both(port, port, P, o, full)
                if verdict(pg2, en2)[0] is None and k not in ("damage", "hang"):
                    k = "flaky"
            cnt["compared"] += sum(map(len, P)) if k != "oracle" else 0
            if k:
                cnt[k] += 1
            if k and k not in ("flaky", "oracle"):
                f.write(json.dumps(dict(bucket=k, n=n, groups=groups, iso=iso, where=w, sql=[f"s{i}: {q}" for i, q, r in pg[0] if r != "waits"], sessions=P, order=o, want=pg[0][:80], got=en[0][:80])) + "\n")
                f.flush()
    print(json.dumps(dict(area=area, counts=cnt)))


if __name__ == "__main__":
    main()
