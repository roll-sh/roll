#!/usr/bin/env python3
"""Who may do what where tables have different owners (area `owners`): owners.py <engine port> <first seed> <seconds> <out.jsonl>

A parent, its child and a grandchild by foreign keys with every action, each of another owner, some partitioned; random
grants, whole and by column; row security with random policies; views (invoker's and owner's rights, barrier, check option);
functions with their owner's rights; triggers that log as whom they run. Roles read, write through tables and views, cascade,
and change the tables, one statement after the other on both servers. After each the answer (an error's text too) and all
rows are compared. 18.6 answers on port RANDOM_QUERIES_PG. A difference is written with every step before it (`history`)."""
import collections, json, random, re, sys, time
from kept import say
from run import PG, Dead, Side, judge

ROLES = ["ow_a", "ow_b", "ow_c", "ow_d"]  # ow_d is a member of ow_a, ow_c of ow_b without its rights (only by SET ROLE).
DO = "DO $$ BEGIN {}; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
CLUSTER = [DO.format(f"CREATE ROLE {x}") for x in ROLES] + [DO.format("GRANT ow_a TO ow_d"), DO.format("GRANT ow_b TO ow_c WITH INHERIT FALSE")]
STATE = "RESET ROLE; RESET row_security; SELECT 'p', x::text FROM p x UNION ALL SELECT 'c', x::text FROM c x UNION ALL SELECT 'g', x::text FROM g x UNION ALL SELECT 'lg', x::text || count(*) FROM lg x GROUP BY x ORDER BY 1, 2"
COLS = {"p": ["id", "k", "v"], "c": ["id", "pid", "v"], "g": ["id", "cid", "v"]}
ACTIONS = ["CASCADE", "CASCADE", "SET NULL", "SET DEFAULT", "NO ACTION", "RESTRICT"]


class Plan:
    """A seed's tables and steps."""

    def __init__(s, r):
        s.r, s.views, s.funcs, s.n = r, {}, [], 0

    def role(s):
        return s.r.choice(ROLES)

    def fk(s, t):
        r, up = s.r, "p" if t == "c" else "c"
        col = r.choice(["id", "id", "k"]) if up == "p" and not s.parts else "id"
        return f"FOREIGN KEY ({COLS[t][1]}) REFERENCES {up} ({col}) ON DELETE {r.choice(ACTIONS)} ON UPDATE {r.choice(ACTIONS)}{r.choice(['', '', '', ' DEFERRABLE INITIALLY DEFERRED', ' DEFERRABLE'])}"

    def cond(s, t):
        a, b, _ = COLS[t]
        return s.r.choice(["true", f"{a} % 2 = 0", f"{a} > 3", f"{b} < 6", "v <> 'v2'", "current_user = 'ow_a'", f"{a} IN (SELECT id FROM {s.r.choice('pc')})" if t == "g" else f"{a} <> 5", "pg_has_role('ow_b', 'MEMBER')", f"{b} IS NOT NULL"])

    def policy(s, t):
        r = s.r
        s.n += 1
        cmd = r.choice(["ALL", "ALL", "SELECT", "INSERT", "UPDATE", "DELETE"])
        return f"CREATE POLICY y{s.n} ON {t} AS {r.choice(['PERMISSIVE', 'PERMISSIVE', 'RESTRICTIVE'])} FOR {cmd} TO {r.choice(['PUBLIC', 'PUBLIC', s.role()])}" + (f" USING ({s.cond(t)})" if cmd != "INSERT" else "") + \
            (f" WITH CHECK ({s.cond(t)})" if cmd == "INSERT" or cmd in ("ALL", "UPDATE") and r.random() < .5 else "")

    def grant(s, t, words="GRANT {} ON {} TO {}"):
        r = s.r
        ps = r.sample(["SELECT", "INSERT", "UPDATE", "DELETE", "REFERENCES", "TRUNCATE", "TRIGGER", "MAINTAIN"], r.choice([1, 2, 3, 4]))
        cols = COLS.get(t) or COLS[s.views[t]]
        ps = [f"{p} ({', '.join(r.sample(cols, r.choice([1, 2])))})" if p in ("SELECT", "INSERT", "UPDATE", "REFERENCES") and r.random() < .25 else p for p in ps]
        return words.format(", ".join(ps) if r.random() < .9 else "ALL", t, r.choice([*ROLES, *ROLES, "PUBLIC"]))

    def schema(s):
        r = s.r
        s.parts = r.random() < .3
        o = [*CLUSTER, "CREATE TABLE lg (who text, what text)", "GRANT ALL ON lg TO PUBLIC", "GRANT ALL ON SCHEMA public TO PUBLIC",
             "CREATE TABLE p (id int PRIMARY KEY, k int" + ("" if s.parts else " UNIQUE") + ", v text)" + (" PARTITION BY RANGE (id)" if s.parts else "")]
        if s.parts:
            o += ["CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (MINVALUE) TO (5)", "CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (5) TO (MAXVALUE)"]
        o += ["CREATE TABLE c (id int PRIMARY KEY, pid int DEFAULT 1, v text)", "CREATE TABLE g (id int PRIMARY KEY, cid int DEFAULT 2, v text)", "INSERT INTO p SELECT i, i, 'v' || i % 3 FROM generate_series(1, 8) i",
              "INSERT INTO c SELECT i, 1 + i % 8, 'v' || i % 3 FROM generate_series(1, 9) i", "INSERT INTO g SELECT i, 1 + i % 9, 'v' || i % 3 FROM generate_series(1, 6) i"]
        o += [f"ALTER TABLE {t} ADD {s.fk(t)}" for t in "cg"]
        for i in range(r.choice([1, 1, 2, 3])):
            t = r.choice("pcg")
            opts = [x for x, c in (("security_invoker", .4), ("security_barrier", .3), (f"check_option = {r.choice(['local', 'cascaded'])}", .3)) if r.random() < c]
            s.views[f"w{i}"] = t
            o.append(f"CREATE VIEW w{i}{f' WITH ({chr(44).join(opts)})' if opts else ''} AS SELECT * FROM {t}{r.choice(['', ' WHERE ' + s.cond(t)])}")
        o.append(f"CREATE FUNCTION who() RETURNS trigger LANGUAGE plpgsql{r.choice(['', '', ' SECURITY DEFINER'])} AS $$ BEGIN INSERT INTO lg VALUES (current_user, TG_OP || ' ' || TG_TABLE_NAME || ' ' || TG_WHEN); IF TG_LEVEL = 'STATEMENT' THEN RETURN NULL; END IF; RETURN coalesce(NEW, OLD); END $$")
        for t in "pcg":
            if r.random() < .7:
                o.append(f"CREATE TRIGGER h{t} {r.choice(['BEFORE', 'AFTER'])} {r.choice(['INSERT OR UPDATE OR DELETE', 'UPDATE OR DELETE', 'DELETE'])} ON {t} FOR EACH {r.choice(['ROW', 'ROW', 'STATEMENT'])} EXECUTE FUNCTION who()")
        for i in range(r.choice([0, 1, 2])):
            t = r.choice("pcg")
            body = r.choice([f"DELETE FROM {t} WHERE id = $1", f"UPDATE {t} SET id = id + 20 WHERE id = $1", f"UPDATE {t} SET v = current_user WHERE id = $1"])
            s.funcs.append(f"f{i}")
            o.append(f"CREATE FUNCTION f{i}(int) RETURNS bigint LANGUAGE {r.choice(['sql', 'plpgsql'])}{r.choice([' SECURITY DEFINER', ' SECURITY DEFINER', ''])} AS $$ BODY $$".replace("LANGUAGE sql", "LANGUAGE SQL"))
            o[-1] = o[-1].replace("BODY", f"{body}; SELECT count(*) FROM {t}" if "LANGUAGE SQL" in o[-1] else f"DECLARE n bigint; BEGIN {body}; GET DIAGNOSTICS n = ROW_COUNT; RETURN n; END")
        for x in [*"pcg", *s.views] + (["p1", "p2"] if s.parts else []):
            if r.random() < .85:
                o.append(f"ALTER {'VIEW' if x in s.views else 'TABLE'} {x} OWNER TO {s.role()}")
        o += [f"ALTER FUNCTION {f}{'()' if f == 'who' else '(int)'} OWNER TO {s.role()}" for f in ["who", *s.funcs] if r.random() < .8]
        for t in "pcg":
            if r.random() < .4:
                o += [f"ALTER TABLE {t} ENABLE ROW LEVEL SECURITY"] + [f"ALTER TABLE {t} FORCE ROW LEVEL SECURITY"] * (r.random() < .4) + [s.policy(t) for _ in range(r.choice([0, 1, 1, 2, 3]))]
        return o + [s.grant(x) for x in [*"pcg", *s.views] for _ in range(r.choice([1, 2, 3]))]

    def write(s):
        """A statement that reads or writes rows."""
        r = s.r
        x = r.choice(["p", "p", "c", "c", "g", *s.views])
        t = s.views.get(x, x)
        a, b, _ = COLS[t]
        n, w = r.randint(1, 9), r.random()
        where = r.choice([f"id = {n}", f"id = {n}", f"{b} = {n}", f"id > {n}", f"v = 'v{n % 3}'", f"id IN (SELECT id FROM {r.choice(['p', 'c', 'g', *s.views])} WHERE id < {n})"])
        back = r.choice(["", "", "", " RETURNING id", " RETURNING *", f" RETURNING {b}, v", " RETURNING old.v, new.id"])
        if w < .14:
            return f"SELECT {r.choice(['*', 'id', 'count(*)', 'v, ' + b])} FROM {x} WHERE {where}{r.choice(['', '', ' FOR UPDATE', ' FOR KEY SHARE'])}".replace("count(*) FROM", "count(*) FROM") if r.random() < .7 else f"SELECT x.id, y.v FROM {x} x JOIN {r.choice(['p', 'c', 'g'])} y ON x.id = y.id"
        if w < .32:
            new = r.choice([n, n + 10, n + 20])
            return f"INSERT INTO {x} " + r.choice([f"VALUES ({new}, {r.choice([n, 1, 'NULL', 99])}, 'n')", f"(id) VALUES ({new})", f"(id, {b}) SELECT id + 30, {b} FROM {t} WHERE {where}", f"VALUES ({new}, {n}, 'n') ON CONFLICT DO NOTHING",
                                                  f"VALUES ({n}, {n}, 'n') ON CONFLICT (id) DO UPDATE SET v = {r.choice(['excluded.v', chr(39) + 'u' + chr(39)])}"]) + back.replace("old.v, new.id", "id")
        if w < .6:
            return f"UPDATE {x} SET {r.choice([f'id = id + {r.choice([10, 20])}', f'id = id + 40', f'{b} = {r.choice([n, chr(78) + chr(85) + chr(76) + chr(76), b])}', 'v = v || 1', 'v = DEFAULT'])} WHERE {where}{back}"
        if w < .84:
            return f"DELETE FROM {x} WHERE {where}{back.replace(', new.id', ', old.id')}"
        if w < .92:
            u = r.choice("pcg")
            return f"MERGE INTO {x} m USING (SELECT id FROM {u} WHERE id < {n}) q ON m.id = q.id WHEN MATCHED THEN {r.choice(['DELETE', 'UPDATE SET v = 1', 'UPDATE SET id = m.id + 20', 'DO NOTHING'])}" + r.choice(["", f" WHEN NOT MATCHED THEN INSERT (id, v) VALUES (q.id, 'm')", " WHEN NOT MATCHED BY SOURCE THEN DELETE"])
        if s.funcs and w < .97:
            return f"SELECT {r.choice(s.funcs)}({n})"
        return f"TRUNCATE {t}{r.choice(['', ' CASCADE'])}"

    def change(s):
        """A statement that changes tables, rights or policies."""
        r, t = s.r, s.r.choice("pcg")
        x = r.choice([t, *s.views])
        ch = r.choice("cg")
        return r.choice([s.grant(x), s.grant(x), s.grant(x, "REVOKE {} ON {} FROM {}"), s.grant(x, "REVOKE {} ON {} FROM {} CASCADE"), s.grant(x) + " WITH GRANT OPTION", s.policy(t), f"DROP POLICY IF EXISTS y{r.randint(1, max(1, s.n))} ON {t}",
                         f"ALTER TABLE {t} {r.choice(['ENABLE', 'DISABLE', 'FORCE', 'NO FORCE'])} ROW LEVEL SECURITY", f"ALTER TABLE {x} OWNER TO {s.role()}", f"ALTER TABLE {ch} ADD CONSTRAINT z{r.randint(1, 3)} {s.fk(ch)}{r.choice(['', ' NOT VALID', ' NOT VALID'])}",
                         f"ALTER TABLE {ch} VALIDATE CONSTRAINT z{r.randint(1, 3)}", f"ALTER TABLE {ch} DROP CONSTRAINT z{r.randint(1, 3)}", f"ALTER TABLE {ch} DROP CONSTRAINT {ch}_{COLS[ch][1]}_fkey", f"ALTER TABLE {t} {r.choice(['DISABLE', 'ENABLE', 'ENABLE ALWAYS'])} TRIGGER {r.choice(['USER', 'ALL', 'h' + t])}",
                         f"ALTER FUNCTION who() OWNER TO {s.role()}", f"ALTER FUNCTION who() SECURITY {r.choice(['DEFINER', 'INVOKER'])}", *([f"ALTER VIEW {r.choice([*s.views])} SET (security_invoker = {r.choice(['true', 'false'])})"] if s.views else [])])

    def step(s):
        """Messages of one step; the first sets the role."""
        r = s.r
        who = "RESET ROLE" if r.random() < .06 else f"SET ROLE {s.role()}"
        k = r.random()
        if k < .72:
            return [who, s.write()]
        if k < .84:
            return [who if r.random() < .6 else "RESET ROLE", s.change()]
        if k < .88:
            return [who, "SET row_security = off", s.write(), "RESET row_security"]
        ms = [who, f"BEGIN{r.choice(['', '', ' ISOLATION LEVEL REPEATABLE READ', ' ISOLATION LEVEL SERIALIZABLE'])}", s.write()]
        for _ in range(r.choice([1, 2, 3])):
            ms += r.choice([[f"SET LOCAL ROLE {s.role()}"], ["SET CONSTRAINTS ALL IMMEDIATE"], ["SET CONSTRAINTS ALL DEFERRED"], ["SAVEPOINT a", s.write(), "ROLLBACK TO a"], []]) + [s.write() if r.random() < .8 else s.change()]
        return ms + [r.choice(["COMMIT", "COMMIT", "ROLLBACK"])]


def text(a):
    """An answer to compare: an error with its text."""
    return re.sub(r"\s+", " ", str(a[2]).split("\n")[0]) if a[0] else None


def turns(port, seed, end, n, out):
    while time.time() < end:
        r = random.Random(f"owners-{seed}")
        plan, db = Plan(r), f"owners_{seed}"
        ddl = plan.schema()
        sides = pg, en = Side(PG, db, "UTC", 1), Side(port, db + "e", "UTC", 1)
        for s in sides:
            say(s, f"ALTER DATABASE {s.db} SET statement_timeout = 8000")
            s.c.close()
            s.c = s.connect(s.db)
        past, apart = [], False

        def both(m, i):
            """Whether the two still agree after m."""
            w, g = say(pg, m), say(en, m)
            n["queries"] += 1
            if w[0] in ("GONE", "57014"):
                n["pg-gone" if w[0] == "GONE" else "pg-slow"] += 1
                return False
            n["pg-errors"] += bool(w[0])
            n["with-rows"] += bool(w[1])
            n["compared"] += 1
            b = "crash" if g[0] == "GONE" else "slow" if g[0] == "57014" else judge(w, g, False)
            wording = not b and w[0] and text(w) != text(g)  # (Two rights are missing: which is asked for first. Nothing has changed.)
            b = "error" if wording else b
            if b and b != "repr":
                n[b] += 1
                out.write(json.dumps(dict(bucket=b, area="owners", seed=seed, i=i, sql=m, ddl=ddl, history=past + [m], ordered=False, want=[w[0], w[1][:40], w[2], len(w[1])], got=[g[0], g[1][:40], g[2], len(g[1])])) + "\n")
                out.flush()
                if b == "crash":
                    en.open()
                return bool(wording)
            return True

        for q in ddl:
            if not both(q, -1):
                apart = True
                break
            past.append(q)
        past = []
        for i in range(60):
            if apart or time.time() > end:
                break
            for m in plan.step() + [STATE]:
                if not both(m, i):
                    apart = True
                    break
                if m != STATE:
                    past.append(m)
        for s in sides:
            say(s, "ROLLBACK")
            s.drop()
        seed += 1
    return seed


def main():
    port, seed, secs, path = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
    n = collections.Counter()
    with open(path, "a") as out:
        try:
            seed = turns(port, seed, time.time() + secs, n, out)
        except Dead as e:
            n["dead"] += 1
            print(f"dead: {e}")
    print(json.dumps(dict(area="owners", next=seed, counts=n)))


if __name__ == "__main__":
    main()
