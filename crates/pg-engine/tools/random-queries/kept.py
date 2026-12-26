#!/usr/bin/env python3
"""Plans that are kept, run with other values (area `kept`): kept.py <engine port> <first seed> <seconds> <out.jsonl>

One text again and again in one session with other constants: as a simple query (the engine keeps those plans too),
prepared, in a PL/pgSQL and in an SQL function; between the runs statistics, indexes, rows and settings change.
18.6 answers on port RANDOM_QUERIES_PG. A difference is written with the whole session up to it (`history`)."""
import collections, json, random, sys, time
from pgc import Gone
from run import PG, Dead, Side, answer, judge

DRAW = {"a": lambda r: r.randrange(9), "b": lambda r: r.randrange(11), "id": lambda r: r.choice([1, 5, 50, 399, -1]), "e": lambda r: r.randrange(4), "s": lambda r: f"'k{r.randrange(13)}'",
        "d": lambda r: f"'2024-01-{r.randrange(1, 21):02}'", "n": lambda r: r.choice(["0.5", "1.5", "3", "7.5"]), "f": lambda r: r.choice(["true", "false"])}
TYPE = {"a": "int", "b": "bigint", "id": "int", "e": "int", "s": "text", "d": "date", "n": "numeric", "f": "bool"}
INDEXES = ["(id)", "(a)", "(b)", "(a, b)", "(s)", "(f)", "(d)", "(a) WHERE f", "(b) WHERE a = 1", "(b) WHERE a > 3", "(s text_pattern_ops)", "((a + 1))", "(n)", "(b, id)", "(id) WHERE s = 'k1'"]
BETWEEN = ["ANALYZE t", "ANALYZE u", "CREATE INDEX nx ON t (a, id)", "DROP INDEX IF EXISTS nx", "DROP INDEX IF EXISTS tx0", "INSERT INTO t SELECT id + 1000, a, b, f, s, d, n, e FROM t WHERE id < 30",
           "DELETE FROM t WHERE id > 1000", "SET enable_seqscan = off", "RESET enable_seqscan", "SET enable_partition_pruning = off", "RESET enable_partition_pruning", "SET enable_indexscan = off", "RESET ALL",
           "SET datestyle = 'SQL, DMY'; SET datestyle = 'ISO'", "ALTER TABLE t ALTER e SET DEFAULT 1", "ALTER TABLE u ADD COLUMN IF NOT EXISTS y int DEFAULT 3", "TRUNCATE u", "VACUUM t"]


def schema(r):
    o = []
    for t in "tu":
        part = r.random() < .3
        o.append(f"CREATE TABLE {t} (id int, a int, b bigint, f bool, s text, d date, n numeric, e int)" + (" PARTITION BY LIST (a)" if part else ""))
        if part:
            o += [f"CREATE TABLE {t}1 PARTITION OF {t} FOR VALUES IN (1, 2)", f"CREATE TABLE {t}2 PARTITION OF {t} FOR VALUES IN (3, 0)", f"CREATE TABLE {t}d PARTITION OF {t} DEFAULT"]
        o.append(f"INSERT INTO {t} SELECT i, nullif((i * 7) % 9, 8), (i * 3) % 11, i % 3 = 0, 'k' || (i * 5) % 13, date '2024-01-01' + i % 20, (i % 17) / 2.0, i % 4 FROM generate_series(1, {r.choice([20, 100, 400])}) i")
        o += [f"CREATE INDEX {t}x{k} ON {t} {x}" for k, x in enumerate(r.sample(INDEXES, r.choice([0, 2, 3, 5])))]
        if r.random() < .7:
            o.append(f"ANALYZE {t}")
    return o


class Text:
    """A query with a place \x01k\x02 for the k-th value; `cols` names the column each value is like."""

    def __init__(s, r):
        s.r, s.cols = r, []
        s.text, s.ordered = s.make()

    def v(s, c):
        s.cols.append(c)
        return f"\x01{len(s.cols) - 1}\x02"

    def fill(s, vals):
        t = s.text
        for i, v in enumerate(vals):
            t = t.replace(f"\x01{i}\x02", str(v))
        return t

    def pred(s, t, d=0):
        r, x, c = s.r, s.r.random(), s.r.choice(["a", "a", "b", "b", "id", "e", "s", "d", "n", "f"])
        k = f"{t}.{c}"
        if c == "f" and x < .7:
            return r.choice([f"{k} = {s.v(c)}", f"{k} <> {s.v(c)}", f"{s.v(c)} = {k}", f"{k} IS NOT DISTINCT FROM {s.v(c)}", f"{k} AND {s.v(c)}", f"{k} IN ({s.v(c)}, {s.v(c)})", f"({k} OR {s.v(c)})"])
        if x < .35:
            return f"{k} = {s.v(c)}"
        if x < .55:
            return f"{k} {r.choice(['<', '<=', '>', '>=', '<>'])} {s.v(c)}"
        if x < .65:
            return f"{k} {r.choice(['IN', 'NOT IN'])} ({s.v(c)}, {s.v(c)}{', ' + s.v(c) if r.random() < .4 else ''})"
        if x < .7:
            return f"{k} BETWEEN {s.v(c)} AND {s.v(c)}"
        if x < .75:
            return f"{t}.a + {s.v('a')} = {s.v('b')}"
        if x < .78:
            return f"{t}.s LIKE {s.v('s')}"
        if x < .81:
            return f"coalesce({k}, {s.v(c)}) = {s.v(c)}"
        if x < .84:
            return f"{s.v('a')} = {s.v('a')}"
        if x < .87:
            return f"{k} = ANY (ARRAY[{s.v(c)}, {s.v(c)}]::{TYPE[c]}[])"
        if d < 2:
            return r.choice([f"({s.pred(t, d + 1)} OR {s.pred(t, d + 1)})", f"NOT ({s.pred(t, d + 1)})", f"({s.pred(t, d + 1)} AND {s.pred(t, d + 1)})"])
        return f"{k} IS NOT NULL"

    def make(s):
        """(text, whether its rows have one order)"""
        r, x = s.r, s.r.random()
        w = " AND ".join(s.pred("t") for _ in range(r.choice([1, 1, 2, 2, 3])))
        if x < .3:
            return f"SELECT t.id, t.a, t.b, t.s FROM t WHERE {w} ORDER BY {r.choice(['1', '1 DESC', '2, 1', '3 DESC, 1', '4, 1', 't.a + ' + s.v('a') + ', 1', 't.id'])}{r.choice(['', '', ' LIMIT 5', ' LIMIT 3 OFFSET 2'])}", True
        if x < .4:
            return f"SELECT count(*), max(t.id), {s.v('a')} FROM t WHERE {w}", False
        if x < .5:
            return f"SELECT {r.choice(['t.a', 't.e', 't.f'])}, count(*), sum(t.b) FROM t WHERE {w} GROUP BY 1{r.choice(['', ' HAVING count(*) > ' + s.v('a')])} ORDER BY 1", True
        if x < .55:
            return f"SELECT DISTINCT ON (1) t.a, t.id FROM t WHERE {w}{r.choice([' ORDER BY 1, 2', ' ORDER BY t.a, t.id'])}", True
        if x < .58:
            return f"SELECT DISTINCT t.a, t.e + {s.v('e')} FROM t WHERE {w}", False
        if x < .62:
            return f"SELECT t.id, row_number() OVER (ORDER BY t.id) + {s.v('a')} FROM t WHERE {w} ORDER BY 1", True
        if x < .85:
            w += " AND " + s.pred("u") if r.random() < .6 else ""
            on = r.choice(["id = u.id", "a = u.a", "b = u.id", "s = u.s"])
            return f"SELECT t.id, u.id, u.b FROM t {r.choice(['JOIN', 'LEFT JOIN', 'JOIN'])} u ON t.{on}{' AND ' + s.pred('u') if r.random() < .5 else ''} WHERE {w} ORDER BY 1, 2{r.choice(['', ' LIMIT 7'])}", True
        if x < .93:
            return f"SELECT t.id FROM t WHERE {w} AND {r.choice(['', 'NOT '])}EXISTS (SELECT 1 FROM u WHERE u.a = t.a AND {s.pred('u')}) ORDER BY 1", True
        return f"SELECT x.a, x.c FROM (SELECT t.a, count(*) c FROM t WHERE {w} GROUP BY 1) x WHERE x.a > {s.v('a')} ORDER BY 1", True


def session(r):
    """(kind, messages, whether the rows have one order); the first message prepares, but for `simple`."""
    q, kind = Text(r), r.choice(["simple", "simple", "simple", "prepared", "generic", "plpgsql", "sql"])
    ty, nulls = [TYPE[c] for c in q.cols], r.random() < .15 and kind != "simple"
    text, args = q.fill([f"${k + 1}" for k in range(len(ty))]), ", ".join(ty)
    msgs = []
    if kind in ("prepared", "generic"):
        msgs = [f"DEALLOCATE ALL; SET plan_cache_mode = {'force_generic_plan' if kind == 'generic' else 'auto'}; PREPARE s{f'({args})' if ty else ''} AS {text}"]
    elif kind == "sql":
        msgs = [f"DROP FUNCTION IF EXISTS f; CREATE FUNCTION f({args}) RETURNS SETOF text LANGUAGE sql STABLE AS $$ SELECT (z.*)::text FROM ({text}) z $$"]
    elif kind == "plpgsql":
        msgs = [f"DROP FUNCTION IF EXISTS f; CREATE FUNCTION f({args}) RETURNS SETOF text LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN {text} LOOP RETURN NEXT r::text; END LOOP; END $$"]
    for _ in range(r.choice([4, 8, 12])):
        v = ["NULL" if nulls and r.random() < .3 else DRAW[c](r) for c in q.cols]
        a = ", ".join(map(str, v))
        msgs.append(q.fill(v) if kind == "simple" else f"EXECUTE s{f'({a})' if ty else ''}" if kind in ("prepared", "generic") else f"SELECT * FROM f({a})")
        if r.random() < .12:
            msgs.append(r.choice(BETWEEN))
    return kind, msgs, q.ordered


def say(side, m):
    try:
        return answer(side.c.simple(m))
    except Gone as e:
        try:
            side.open()
        except Dead:
            pass  # (The next statement says it again, once this one is written down.)
        return "GONE", [], str(e)


def main():
    port, seed, secs, path = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
    end, n = time.time() + secs, collections.Counter()
    with open(path, "a") as out:
        try:
            seed = turns(port, seed, end, n, out)
        except Dead as e:
            n["dead"] += 1
            print(f"dead: {e}")
    print(json.dumps(dict(area="kept", next=seed, counts=n)))


def turns(port, seed, end, n, out):
    while time.time() < end:
        r = random.Random(f"kept-{seed}")
        ddl, db = schema(r), f"kept_{seed}"
        sides = pg, en = Side(PG, db, "UTC", 1), Side(port, db + "e", "UTC", 1)
        for s in sides:
            # (The limits of Side are for queries that no one waits for; here a change that only one side makes would spoil the rest.)
            say(s, f"ALTER DATABASE {s.db} SET statement_timeout = 8000")
            s.c.close()
            s.c = s.connect(s.db)  # (Not open(): that sets the limits again.)
            for q in ddl:
                say(s, q)
        apart = False
        for i in range(60):
            if time.time() > end or apart:
                break
            kind, msgs, ordered = session(r)
            for k, m in enumerate(msgs):
                w, g = say(pg, m), say(en, m)
                n["queries"] += 1
                if w[0] == "GONE":  # (18.6 crashed, by this or another shard's statement: its log says which.)
                    n["pg-gone"] += 1
                    break
                if m in BETWEEN and (w[0] or g[0]) and w[0] != g[0] and "57014" in (w[0], g[0]):
                    n["apart"] += 1  # (One side has made the change: the seed ends here.)
                    apart = True
                    break
                n["with-rows"] += bool(w[1])
                n["pg-errors"] += bool(w[0])
                n["compared"] += not w[0]
                if w[0] == "57014" or k == 0 and kind != "simple" and w[0] and g[0]:
                    break
                b = "crash" if g[0] == "GONE" else "slow" if g[0] == "57014" else judge(w, g, ordered)
                if b and b != "repr":
                    n[b] += 1
                    out.write(json.dumps(dict(bucket=b, area="kept", seed=seed, i=i, mode=kind, sql=m, ddl=ddl, history=msgs[:k + 1], ordered=ordered,
                                              want=[w[0], w[1][:40], w[2], len(w[1])], got=[g[0], g[1][:40], g[2], len(g[1])])) + "\n")
                    out.flush()
                    if b == "crash":
                        en.open()
                    break
            for s in sides:
                say(s, "RESET ALL; DEALLOCATE ALL")
        for s in sides:
            s.drop()
        seed += 1
    return seed


if __name__ == "__main__":
    main()
