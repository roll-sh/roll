#!/usr/bin/env python3
"""shrink.py <engine port> <seconds each> <file.jsonl:line>...: a minimal query, settings, schema and rows for a difference.

Token groups are dropped while 18.6 still answers (the same under other plans) and the engine
still differs in the same bucket; then settings; then rows, indexes, constraints and columns.
Writes min/<area>-<seed>-<i>.txt.
"""
import json, os, random, re, sys, time
import gen
from gen import Query, quote
from pgc import Conn, Gone
from run import KINDS, PG, PGSETS, Side, answer, ask, judge, got_of

TOK = re.compile(r"\s+|'(?:[^']|'')*'|\"[^\"]*\"|\x01\d+\x02|\w+|::|<>|<=|>=|\|\||.", re.S)


def toks(s):
    return [t for t in TOK.findall(s) if not t.isspace()]


def join(ts):
    out = ""
    for i, t in enumerate(ts):
        if i and not (t in (",", ")", ".", "::", "[", "]") or ts[i - 1] in ("(", ".", "::", "[")):
            out += " "
        out += t
    return out


def units(ts):
    """Ranges of top-level units: a token or a whole group."""
    u, i = [], 0
    while i < len(ts):
        j = i + 1
        if ts[i] in "([":
            d = 1
            while j < len(ts) and d:
                d += (ts[j] in "([") - (ts[j] in ")]")
                j += 1
        u.append((i, j))
        i = j
    return u


class Case:
    def __init__(s, d, port, secs, tag=""):
        s.d, s.end = d, time.time() + secs
        r = random.Random(f"{d['area']}-{d['seed']}")
        s.sc = KINDS.get(d["area"], gen).Schema(r)
        db = f"sh{tag}_{d['area']}_{d['seed']}_{d['i']}"
        s.pg, s.en = Side(PG, db, s.sc.tz, 1), Side(port, db + "e", s.sc.tz, 1)
        for q in s.sc.ddl():
            s.pg.c.simple(q), s.en.c.simple(q)
        s.pg.open(), s.en.open()
        s.raw, s.mode, s.st = d["raw"], d["mode"], d["settings"].split("; ")
        s.which, s.bucket = d["which"], d["bucket"]
        s.steps, s.tries = [], 0
        s.long = d["step"] > 0

    def close(s):
        s.pg.drop(), s.en.drop()

    def bad(s, raw=None, mode=None, st=None, pre=(), long=None):
        """The two answers if the case still differs, else None."""
        s.tries += 1
        raw, mode, st, long = raw or s.raw, mode or s.mode, s.st if st is None else st, s.long if long is None else long
        q = Query(raw, s.d["params"], set(), s.d["ordered"], s.d["dml"])
        text = q.render(s.which)
        tail = f"; {q.dml}" if q.dml else ""
        head = "BEGIN; " + "".join(x + "; " for x in pre) if pre or q.dml else ""
        end = "; ROLLBACK" if head else ""
        want = ask(s.pg.c, head + text + tail + end, "RESET ALL")
        if head and want[0]:
            s.pg.c.simple("ROLLBACK")
        if want[0] and (s.bucket != "error" or want[0] in ("42601", "42703", "42P01", "57014", "42P02", "42803", "42P10", "42883", "42725")):
            return None
        base = "; ".join(st)
        for k in ((s.which,) if not long else (1 - s.which, s.which, 1 - s.which, s.which)):
            if mode in ("force_generic_plan", "force_custom_plan", "auto"):
                p, used = q.prepared()
                s.en.c.simple(base + f"; SET plan_cache_mode = {mode}; DEALLOCATE ALL")
                ex = "EXECUTE s1" + (" (" + ", ".join(quote(q.params[i][1][k]) for i in used) + ")" if used else "")
                a = answer(s.en.c.simple(f"PREPARE s1 AS {p}")) if k == s.which or not long else (None, [], "")
                got = a if a[0] else got_of(s.en, mode, head + ex + tail + end)
            elif mode == "ext":
                p, used = q.prepared()
                s.en.c.simple(base + "; DEALLOCATE ALL")
                s.en.c.named.discard("x1")
                got = got_of(s.en, "ext", (p, [q.params[i][1][k] for i in used]))
            elif mode.startswith("cursor"):
                s.en.c.simple(base)
                n = int(mode.split()[1])
                f = f"FETCH {n} FROM c; MOVE BACKWARD ALL FROM c; FETCH ALL FROM c" if "+scroll" in mode else f"FETCH {n} FROM c; FETCH ALL FROM c"
                got = got_of(s.en, mode, f"{head or 'BEGIN; '}DECLARE c {'SCROLL ' if '+scroll' in mode else ''}CURSOR FOR {q.render(k)}; {f}; ROLLBACK")
            else:
                s.en.c.simple(base)
                got = got_of(s.en, mode, head + q.render(k) + tail + end)
        b = "crash" if got[0] == "GONE" else "slow" if got[0] == "57014" else judge(want, got, s.d["ordered"])
        if b != s.bucket or s.bucket == "error" and got[0] != s.d["got"][0]:
            return None
        if s.bucket in ("rows", "order", "error"):
            for ps in PGSETS:
                o = ask(s.pg.c, head + text + tail + end, "RESET ALL; " + ps)
                if head and o[0]:
                    s.pg.c.simple("ROLLBACK")
                if o[0] == "57014" or judge(want, o, s.d["ordered"]) is not None:
                    s.pg.c.simple("RESET ALL")
                    return None
            s.pg.c.simple("RESET ALL")
        return want, got

    def late(s):
        return time.time() > s.end

    def text(s):
        ts = toks(s.raw)
        changed = True
        while changed and not s.late():
            changed = False
            # Ranges of units, at every nesting level, longest first.
            spans = []

            def walk(a, b):
                u = [(a + x, a + y) for x, y in units(ts[a:b])]
                for size in (32, 16, 12, 8, 7, 6, 5, 4, 3, 2, 1):
                    for i in range(0, len(u) - size + 1):
                        spans.append((u[i][0], u[i + size - 1][1]))
                for x, y in u:
                    if y - x > 2:
                        spans.append((x, x + 1, y - 1, y))  # the brackets alone
                        walk(x + 1, y - 1)

            walk(0, len(ts))
            spans.sort(key=lambda z: -(z[-1] - z[0]) if len(z) == 2 else 0)
            i = 0
            while i < len(spans) and not s.late():
                z = spans[i]
                i += 1
                new = ts[:z[0]] + ts[z[1]:] if len(z) == 2 else ts[:z[0]] + ts[z[1]:z[2]] + ts[z[3]:]
                if not new or "LIMIT" in new and ts.count("ORDER") != new.count("ORDER") and ts.count("LIMIT") == new.count("LIMIT"):
                    continue
                if s.bad(join(new)):
                    ts, s.raw, changed = new, join(new), True
                    break

    def run(s):
        first = s.bad()
        if not first:
            return False
        if s.long and s.bad(long=False):
            s.long = False
        if s.mode != "simple" and s.bad(mode="simple"):
            s.mode = "simple"
        if len(s.st) > 2 and s.bad(st=["RESET ALL", "SET max_parallel_workers_per_gather = 0"]):
            s.st = ["RESET ALL", "SET max_parallel_workers_per_gather = 0"]
        for x in list(s.st[1:]):
            y = [z for z in s.st if z != x]
            if s.bad(st=y):
                s.st = y
        s.text()
        used = [t for t in s.sc.tables if re.search(rf"\b{t.name}\b", s.raw)]
        views = [t for t in s.sc.tables if t.kind == "view"]
        if any(t.kind == "view" for t in used):
            used = s.sc.tables
        # Rows by halves, then indexes, constraints, columns.
        def attempt(q):
            if s.late():
                return False
            a = answer(s.pg.c.simple(f"BEGIN; {q}; ROLLBACK"))
            if a[0]:
                s.pg.c.simple("ROLLBACK")
                return False
            if s.d["dml"] or not s.bad(pre=[q]):
                return False
            s.pg.c.simple(q), s.en.c.simple(q)
            if s.bad():
                s.steps.append(q)
                return True
            return s.undo()
        for t in used:
            if t.kind == "view":
                continue
            ids = [x[0] for x in s.pg.c.simple(f"SELECT rid FROM {t.name}")[0][1]]
            size = max(1, len(ids) // 2)
            while ids and not s.late():
                i = 0
                while i < len(ids):
                    cut = ids[i:i + size]
                    if attempt(f"DELETE FROM {t.name} WHERE rid IN ({', '.join(cut)})"):
                        del ids[i:i + size]
                    else:
                        i += size
                if size == 1:
                    break
                size = max(1, size // 2)
        for name, tab in [tuple(x) for x in s.pg.c.simple("SELECT c.relname, t.relname FROM pg_index i JOIN pg_class c ON c.oid = indexrelid JOIN pg_class t ON t.oid = indrelid WHERE t.relnamespace = 'public'::regnamespace AND NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conindid = indexrelid)")[0][1]]:
            attempt(f"DROP INDEX {name}")
        for name, tab in [tuple(x) for x in s.pg.c.simple("SELECT conname, conrelid::regclass FROM pg_constraint WHERE conrelid <> 0 AND contype IN ('p', 'u') AND conparentid = 0")[0][1]]:
            attempt(f"ALTER TABLE {tab} DROP CONSTRAINT {name}")
        for t in used:
            if t.kind != "view":
                for c, _, _ in t.cols:
                    if not re.search(rf"\b{c}\b", s.raw):
                        attempt(f"ALTER TABLE {t.name} DROP COLUMN {c} CASCADE")
        return True

    def undo(s):
        """The step can't be taken for good: the case ends as it was before it."""
        s.end = 0
        s.note = "(a step held in its transaction, not after it)"
        return False

    def report(s):
        w, g = s.bad() or (("?", [], ""), ("?", [], ""))
        o = [f"-- {s.d['area']} seed {s.d['seed']} query {s.d['i']}: {s.bucket}; mode {s.mode}{' (repeated)' if s.long else ''}, which {s.which}; {s.tries} tries", "-- " + "; ".join(s.st)]
        for t in s.sc.tables:
            if re.search(rf"\b{t.name}\b", s.raw):
                o += ["-- " + q[:300] for q in s.sc.ddl() if re.search(rf"\b{t.name}\w?\b", q.split("(")[0]) and not q.startswith("INSERT")]
                if t.kind != "view":
                    r = s.pg.c.simple(f"SELECT * FROM {t.name}")[0][1]
                    h = [x[0] for x in s.pg.c.simple(f"SELECT attname || ' ' || format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = '{t.name}'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum")[0][1]]
                    ix = [x[0] for x in s.pg.c.simple(f"SELECT pg_get_indexdef(indexrelid) || CASE WHEN indisvalid THEN '' ELSE ' INVALID' END FROM pg_index WHERE indrelid = '{t.name}'::regclass")[0][1]]
                    o += [f"--   {t.name} now ({', '.join(h)}); stats {getattr(t, 'state', '')}; {'; '.join(ix)}", f"--   {len(r)} rows: {r[:6]}"]
        o += [s.raw.replace("\x01", "{").replace("\x02", "}") + ";"]
        if "\x01" in s.raw:
            o.append(f"-- as run: {Query(s.raw, s.d['params'], set(), False).render(s.which)}")
        o += [f"-- 18.6   {w[0] or ''} {len(w[1])} rows {w[1][:6]} {w[2][:200]}", f"-- engine {g[0] or ''} {len(g[1])} rows {g[1][:6]} {g[2][:300]}"]
        e = answer(s.en.c.simple("; ".join(s.st) + f"; EXPLAIN (COSTS off) {Query(s.raw, s.d['params'], set(), False).render(s.which)}"))
        o += ["--   " + str(x[0]) for x in e[1][:40]]
        return "\n".join(o)


def main():
    port, secs = int(sys.argv[1]), float(sys.argv[2])
    os.makedirs("min", exist_ok=True)
    for a in sys.argv[3:]:
        f, _, ln = a.partition(":")
        d = json.loads(open(f).read().split("\n")[int(ln)])
        c = Case(d, port, secs, str(os.getpid()))
        try:
            ok = c.run()
            t = c.report() if ok else f"-- {d['area']} seed {d['seed']} query {d['i']}: not again\n{d['sql']}"
        finally:
            c.close()
        open(f"min/{d['area']}-{d['seed']}-{d['i']}-{d['bucket']}.txt", "w").write(t + "\n")
        print(t, "\n", flush=True)


if __name__ == "__main__":
    main()
