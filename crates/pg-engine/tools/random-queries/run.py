#!/usr/bin/env python3
"""One shard: run.py <engine port> <area> <first seed> <seconds> <out.jsonl> [<queries a schema>]

Each seed is a schema in databases of its own on 18.6 (port RANDOM_QUERIES_PG) and on the engine; a query runs once on
18.6 (twice with two sets of parameters) and three or more ways on the engine. A difference goes
to <out.jsonl> with everything to repeat it, in a bucket:
  rows     other rows (18.6 gives the same under other plans)      order    same rows, wrong order
  error    one side fails, or with another SQLSTATE                 crash    connection lost
  repr     the same up to equal values' spelling                    vague    18.6 itself varies by plan
  slow     the engine passes 2.5 s where 18.6 answers
One query in twenty also runs inside a function (functions.py).
  pg-wrong 18.6 gives the engine's rows once its unique keys are gone (NO_KEYS): 18.6's fault
18.6 crashes too, now and then, and drops every connection: the query is counted (`pg-gone`) and the shard goes on; the
server's log names the statement. A server that doesn't come back within 30 s ends the shard (`dead`).
"""
import collections, json, os, random, re, sys, time
import collated, counted, ctes, deep, equal, everyday, functions, gen, items, leaks, outer, passed, placed, pulled, selfjoins, wider
from gen import settings, quote
from pgc import Conn, Gone

PG = int(os.environ["RANDOM_QUERIES_PG"])
KINDS = {"collated": collated, "counted": counted, "selfjoins": selfjoins, "pulled": pulled, "everyday": everyday, "passed": passed, "nested": passed, "ctes": ctes, "images": ctes.Images, "leaks": leaks, "equal": equal, "deep": deep, "outer": outer, "items": items, "placed": placed, "types": wider, "nodes": wider}  # (Any other area is gen.py's.)
NUM = re.compile(r"-?\d+\.\d*?0*$")
PGSETS = ["SET enable_self_join_elimination = off", "SET enable_memoize = off", "SET enable_hashjoin = off; SET enable_hashagg = off", "SET enable_mergejoin = off; SET enable_sort = off", "SET enable_nestloop = off; SET enable_indexscan = off",
          "SET enable_seqscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off"]


# A query without a row on 18.6 mostly tests nothing: its sub-selects weren't run (in half of the queries of everyday, classes, constructs
# and passed that had one). This share of them isn't asked of the engine; the seeds, and what comes of them, stay as they were. (The rest
# is: a condition lost, a wrong NOT IN or anti join shows as rows where there should be none. An error of 18.6 always is.)
EMPTY = .82
# The share of the queries that run in a function too (functions.py; RANDOM_QUERIES_FN asks for more).
FN = float(os.environ.get("RANDOM_QUERIES_FN", .05))


# Without its unique keys 18.6 can't take a LEFT JOIN for one that adds nothing and remove it. 18.6 loses a WHERE clause there
# (`FROM (p LEFT JOIN t ON t.id = p.id) LEFT JOIN (SELECT 2 x) s ON true WHERE s.x = p.x` returns every row of p; 18.7 is right).
NO_KEYS = """DO $x$ DECLARE c record; BEGIN
FOR c IN SELECT conrelid::regclass t, conname n FROM pg_constraint WHERE contype IN ('p', 'u') AND conparentid = 0 AND connamespace = 'public'::regnamespace LOOP
EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I CASCADE', c.t, c.n); END LOOP;
FOR c IN SELECT i.oid::regclass n FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid WHERE x.indisunique AND i.relnamespace = 'public'::regnamespace AND NOT i.relispartition LOOP
EXECUTE format('DROP INDEX %s CASCADE', c.n); END LOOP; END $x$"""


def without_keys(c, q, which):
    """18.6's answer to `q` with no unique key in the database; an error where the query needs one."""
    o = ask(c, f"BEGIN; {NO_KEYS}; {q.render(which)}" + (f"; {q.dml}" if q.dml else "") + "; ROLLBACK", "RESET ALL")
    if o[0]:
        c.simple("ROLLBACK")
    return o


def norm(v):
    if v is None:
        return "\0"
    if re.fullmatch(r"-?\d+\.\d+", v):
        v = v.rstrip("0").rstrip(".")
    return re.sub(r"(\.\d*?)0+(?=\D|$)", r"\1", v).casefold().rstrip()


def key(rows, n=False):
    return sorted(tuple(norm(x) if n else ("\0" if x is None else "=" + x) for x in r) for r in rows)


def answer(res):
    """(sqlstate or None, rows of all statements)."""
    for t, rows, code, msg in res:
        if code:
            return code, [], msg
    return None, [r for x in res for r in x[1]], ""


def judge(want, got, ordered):
    if want[0] or got[0]:
        return None if want[0] == got[0] else "error"
    if ordered:
        if want[1] == got[1]:
            return None
        if [tuple(norm(x) for x in r) for r in want[1]] == [tuple(norm(x) for x in r) for r in got[1]]:
            return "repr"
        return "order" if key(want[1], True) == key(got[1], True) else "rows"
    if key(want[1]) == key(got[1]):
        return None
    return "repr" if key(want[1], True) == key(got[1], True) else "rows"


def ask(c, sql, setup=None):
    """Runs a simple query (after `setup`, a message of its own)."""
    if setup:
        c.simple(setup)
    return answer(c.simple(sql))


def modes(q, r):
    """The ways the engine runs `q`: (name, settings, [(message, which parameters)])."""
    d = "RESET ALL; SET max_parallel_workers_per_gather = 0"
    s = "; ".join(settings(r))
    if q.dml:
        w = lambda k: f"BEGIN; {q.render(k)}; {q.dml}; ROLLBACK"
        return [("simple", d, [(w(0), 0)]), ("simple", s, [(w(0), 0)])]
    if "everyday" in q.tags:
        # (Plain queries under the default settings: more of them, not each in more ways.)
        out, text, used = [("simple", "RESET ALL", [(q.render(0), 0)])], *q.prepared()
        if q.params and r.random() < .5:
            ex = lambda k: "EXECUTE s1" + (" (" + ", ".join(quote(q.params[i][1][k]) for i in used) + ")" if used else "")
            out.append(("auto", f"RESET ALL; DEALLOCATE ALL; PREPARE s1 AS {text}", [(ex(k), k) for k in (0, 1)]))
        elif r.random() < .25:
            out.append(("simple", d + "; " + s, [(q.render(0), 0)]))
        return out
    out = [("simple", d, [(q.render(0), 0)]), ("simple", s, [(q.render(0), 0)] + ([(q.render(1), 1), (q.render(0), 0)] if q.params else []))]
    s2 = "; ".join(settings(r))
    x = r.random()
    if q.params:
        text, used = q.prepared()
        ex = lambda k: "EXECUTE s1" + (" (" + ", ".join(quote(q.params[i][1][k]) for i in used) + ")" if used else "")
        for m in r.sample(["force_generic_plan", "force_custom_plan", "auto", "ext"], 2):
            if m == "ext":
                out.append(("ext", s2, [((text, [q.params[i][1][k] for i in used]), k) for k in (0, 1, 0, 1)]))
            else:
                out.append((m, s2 + f"; SET plan_cache_mode = {m}; DEALLOCATE ALL; PREPARE s1 AS {text}", [(ex(k), k) for k in (0, 1, 0)]))
    elif x < .4:
        sc = r.random() < .3 and not re.search(r"\bFOR (UPDATE|NO KEY|SHARE|KEY SHARE)\b", q.text)  # (18.6 refuses a scroll cursor that locks.)
        n = r.choice([1, 3, 10])
        f = f"BEGIN; DECLARE c {'SCROLL ' if sc else ''}CURSOR FOR {q.render(0)}; "
        f += f"FETCH {n} FROM c; MOVE BACKWARD ALL FROM c; FETCH ALL FROM c; ROLLBACK" if sc else f"FETCH {n} FROM c; FETCH ALL FROM c; ROLLBACK"
        out.append((f"cursor{'+scroll' if sc else ''} {n}", s2, [(f, 0)]))
    elif x < .55:
        out.append(("force_generic_plan", s2 + f"; SET plan_cache_mode = force_generic_plan; DEALLOCATE ALL; PREPARE s1 AS {q.render(0)}", [("EXECUTE s1", 0)] * 2))
    else:
        out.append(("simple", s2, [(q.render(0), 0)] * 2))
    return out


class Dead(Exception):
    """A server that doesn't answer any more."""


class Side:
    """A server's connection to one seed's database."""

    def __init__(s, port, db, tz, fresh=None, locale=""):
        s.port, s.db, s.tz = port, db, tz
        if fresh is not None:
            a = s.connect()
            a.simple(f"DROP DATABASE IF EXISTS {db}")
            r = a.simple(f"CREATE DATABASE {db}{locale}")
            assert not r[0][2], r
            a.close()
        s.open()

    def connect(s, *db):
        for _ in range(60):
            try:
                return Conn(s.port, *db)
            except (Gone, OSError) as e:
                why = e
                time.sleep(.5)
        raise Dead(f"{'18.6' if s.port == PG else 'engine'}: {why}")

    def open(s):
        s.c = s.connect(s.db)
        s.c.simple(f"ALTER DATABASE {s.db} SET timezone = '{s.tz}'; ALTER DATABASE {s.db} SET statement_timeout = {400 if s.port == PG else 2500}")
        s.c.close()
        s.c = Conn(s.port, s.db)

    def drop(s):
        s.c.close()
        try:
            a = Conn(s.port)
            a.simple(f"DROP DATABASE IF EXISTS {s.db}")
            a.close()
        except Gone:
            pass


def got_of(e, mode, msg):
    try:
        if mode == "ext":
            r = answer(e.c.ext(msg[0], msg[1], "x1"))
            if r[0]:
                e.c.named.discard("x1")
                e.c.simple("DEALLOCATE ALL")
        else:
            r = answer(e.c.simple(msg))
            if msg.startswith("BEGIN") and r[0]:
                e.c.simple("ROLLBACK")
            if mode.startswith("cursor+scroll") and not r[0]:
                n = int(mode.split()[1])
                all_ = r[1]
                # (The first FETCH's rows come again in the whole.)
                r = (None, all_[min(n, len(all_) - 0):] if len(all_) >= 2 * n else all_[len(all_) // 2:], "") if all_ else r
        return r
    except Gone as x:
        try:
            e.open()
        except Dead:
            pass  # (The caller writes the crash down first; the next statement says it again.)
        return "GONE", [], str(x)


def main():
    port, area, seed, secs, path = int(sys.argv[1]), sys.argv[2], int(sys.argv[3]), float(sys.argv[4]), sys.argv[5]
    per = int(sys.argv[6]) if len(sys.argv) > 6 else 250
    kind = KINDS.get(area, gen)
    end = time.time() + secs
    n = collections.Counter()
    tags = collections.Counter()
    out = open(path, "a")
    try:
        seed = turns(kind, port, area, seed, end, per, n, tags, out)
    except Dead as e:
        n["dead"] += 1
        print(f"dead: {e}")
    print(json.dumps(dict(area=area, next=seed, counts=n, tags=tags)))


def turns(kind, port, area, seed, end, per, n, tags, out):
    """Seed after seed until `end`; the next one."""
    while time.time() < end:
        r = random.Random(f"{area}-{seed}")
        sc = kind.Schema(r)
        db = f"rv_{area}_{seed}"
        lc = getattr(sc, "locale", "")
        pg, en = Side(PG, db, sc.tz, 1, lc), Side(port, db + "e", sc.tz, 1, lc)
        pg.c.simple("SET statement_timeout = 0")
        en.c.simple("SET statement_timeout = 0")
        ddl = sc.ddl()
        for q in ddl:
            a = b = None
            try:
                a = answer(pg.c.simple(q))
                b = answer(en.c.simple(q))
            except Gone as x:
                if a is None:
                    n["pg-gone"] += 1
                    break
                b = "GONE", [], str(x)
            if a[0] != b[0]:
                n["ddl"] += 1
                out.write(json.dumps(dict(bucket="ddl", area=area, seed=seed, sql=q[:400], want=a, got=b)) + "\n")
                out.flush()
            if b[0] == "GONE":
                break
        pg.open(), en.open()
        g = kind.G(r, sc)
        for i in range(per):
            if time.time() > end:
                break
            q = g.query(area)
            rm = random.Random(f"{area}-{seed}-{i}")
            try:
                if q.dml:
                    want = [ask(pg.c, f"BEGIN; {q.render(0)}; {q.dml}; ROLLBACK")]
                    if want[0][0]:
                        pg.c.simple("ROLLBACK")
                else:
                    want = [ask(pg.c, q.render(k)) for k in ((0, 1) if q.params else (0,))]
            except Gone:
                n["pg-gone"] += 1
                pg.open()
                continue
            n["queries"] += 1
            if want[0][0] == "57014" or want[-1][0] == "57014":
                n["pg-slow"] += 1
                continue
            if any(len(w[1]) > 20000 for w in want):
                n["big"] += 1
                continue
            if not (q.dml or want[0][0] or any(w[1] for w in want)) and random.Random(f"{area}-{seed}-{i}-none").random() < EMPTY:
                n["empty"] += 1
                continue
            n["with-rows"] += bool(want[0][1])
            n["pg-errors"] += bool(want[0][0])
            n["compared"] += not want[0][0]
            tags.update(q.tags)
            seen = set()
            asked = [f"BEGIN; {q.render(k)}; {q.dml}; ROLLBACK" if q.dml else q.render(k) for k in range(len(want))]
            ways, rf = modes(q, rm), random.Random(f"{area}-{seed}-{i}-function")
            if rf.random() < FN:
                try:
                    f = functions.function(q, rf, lambda x: ask(pg.c, x), i)
                    if f:
                        name, ddl, msg = f
                        s = "; ".join(settings(rf))
                        o = ask(pg.c, ddl, "RESET ALL")
                        o = o if o[0] else ask(pg.c, msg)
                        if o[0]:
                            pg.c.simple("ROLLBACK")
                        if o[0] != "57014":
                            ways.append((name, f"RESET ALL; {s}; {ddl}", [(msg, len(want))] * 2))
                            want.append(o), asked.append(msg)
                            n["functions"] += 1
                except Gone:
                    n["pg-gone"] += 1
                    pg.open()
            for mode, st, msgs in ways:
                try:
                    pre = answer(en.c.simple(st))
                    if mode == "ext":
                        en.c.named.discard("x1")
                        en.c.simple("DEALLOCATE ALL")
                except Gone as x:
                    pre = ("GONE", [], str(x))
                    en.open()
                for k, (msg, which) in enumerate(msgs):
                    n["runs"] += 1
                    got = pre if pre[0] else got_of(en, mode, msg)
                    b = "crash" if got[0] == "GONE" else "slow" if got[0] == "57014" else judge(want[which], got, q.ordered)
                    if b in ("rows", "order", "error") and b not in seen:
                        # Does 18.6 itself give other rows under other plans?
                        try:
                            for ps in PGSETS:
                                o = ask(pg.c, asked[which], "DISCARD PLANS; RESET ALL; " + ps)  # (A function keeps its plans.)
                                if o[0]:
                                    pg.c.simple("ROLLBACK")
                                if o[0] != "57014" and judge(want[which], o, q.ordered) not in (None, "repr"):
                                    b = "vague"
                                    break
                            # Or without its unique keys, and then the engine's: its own fault, shown.
                            if b in ("rows", "order"):
                                o = without_keys(pg.c, q, which)
                                if not o[0] and judge(o, got, q.ordered) in (None, "repr"):
                                    b = "pg-wrong"
                            pg.c.simple("RESET ALL")
                        except Gone:
                            n["pg-gone"] += 1
                            pg.open()
                    # (leaks.py: only the engine fails, on a row it had to hide.)
                    if b == "error" and area == "leaks" and not want[which][0]:
                        b = "rows"
                    if b and b not in seen:
                        seen.add(b)
                        n[b] += 1
                        out.write(json.dumps(dict(bucket=b, area=area, seed=seed, i=i, mode=mode, settings=st.split("; DEALLOCATE ALL")[0], step=k, which=which, raw=q.text, params=q.params, sql=asked[which] if mode.startswith("function") else q.render(which), dml=q.dml, ordered=q.ordered, tags=sorted(q.tags),
                                                  want=[want[which][0], want[which][1][:40], want[which][2], len(want[which][1])], got=[got[0], got[1][:40], got[2], len(got[1])])) + "\n")
                        out.flush()
        pg.drop(), en.drop()
        seed += 1
    return seed


if __name__ == "__main__":
    main()
