"""Who holds which right from whom (area `rings`): the same random GRANT .. WITH GRANT OPTION / GRANTED BY, REVOKE [GRANT OPTION FOR] .. CASCADE,
memberships with their options, changes of owner, SET ROLE, DROP OWNED, REASSIGN and default privileges on both servers, over tables, columns,
schemas, functions, types and sequences. After every statement its error and every ACL and membership are compared: rings of grantors, rights
whose basis goes, grantors chosen for a member.  rings.py <port> <seed> <seconds> <out>  (RANDOM_QUERIES_PG: 18.6's port)"""
import collections, json, os, random, re, sys, time
from pgc import Conn, Gone

# (An ACL that says no more than the defaults may be stored or left out: asked for as what it means, `coalesce(.., acldefault(..))`.)
STATE = ["SELECT n.nspname || '.' || relname, relkind, pg_get_userbyid(relowner), coalesce(relacl, acldefault((CASE relkind WHEN 'S' THEN 's' ELSE 'r' END)::\"char\", relowner))::text FROM pg_class c JOIN pg_namespace n ON n.oid = relnamespace WHERE nspname LIKE 'rg%' AND relkind IN ('r', 'v', 'S') ORDER BY 1",
         "SELECT attrelid::regclass::text, attname, attacl::text FROM pg_attribute WHERE attacl IS NOT NULL AND attrelid > 16384 ORDER BY 1, 2",
         "SELECT nspname, pg_get_userbyid(nspowner), coalesce(nspacl, acldefault('n', nspowner))::text FROM pg_namespace WHERE nspname LIKE 'rg%' ORDER BY 1",
         "SELECT proname, pg_get_userbyid(proowner), coalesce(proacl, acldefault('f', proowner))::text FROM pg_proc JOIN pg_namespace n ON n.oid = pronamespace WHERE nspname LIKE 'rg%' ORDER BY 1",
         "SELECT typname, pg_get_userbyid(typowner), coalesce(typacl, acldefault('T', typowner))::text FROM pg_type JOIN pg_namespace n ON n.oid = typnamespace WHERE nspname LIKE 'rg%' AND typtype = 'e' ORDER BY 1",
         "SELECT pg_get_userbyid(defaclrole), defaclobjtype, coalesce(nspname, '-'), (SELECT string_agg(x::text, ',' ORDER BY x::text) FROM unnest(defaclacl) x) FROM pg_default_acl LEFT JOIN pg_namespace n ON n.oid = defaclnamespace WHERE cardinality(defaclacl) > 0 ORDER BY 1, 2, 3",
         "SELECT pg_get_userbyid(roleid), pg_get_userbyid(member), pg_get_userbyid(grantor), admin_option, inherit_option, set_option FROM pg_auth_members WHERE pg_get_userbyid(roleid) LIKE replace(current_database(), 'rings_', 'g') || '!_%' ESCAPE '!' ORDER BY 1, 2, 3"]
RIGHTS = {"TABLE": ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "MAINTAIN", "ALL"], "COLUMN": ["SELECT", "INSERT", "UPDATE", "REFERENCES"], "SCHEMA": ["USAGE", "CREATE", "ALL"], "FUNCTION": ["EXECUTE", "ALL"], "TYPE": ["USAGE"], "SEQUENCE": ["USAGE", "SELECT", "UPDATE", "ALL"]}
THINGS = {"TABLE": ["rg.t", "rg.u", "rg.v"], "COLUMN": ["rg.t", "rg.u"], "SCHEMA": ["rg", "rg2"], "FUNCTION": ["rg.f()"], "TYPE": ["rg.e"], "SEQUENCE": ["rg.s"]}


def answer(c, sql):
    """(what a statement said, its rows)"""
    for tag, rows, state, msg in c.simple(sql):
        if state:
            return [state, msg], None
        got = rows
    return "ok", got


def state(c):
    out = []
    for q in STATE:
        a, rows = answer(c, q)
        assert a == "ok", (q, a)
        out.append([list(r) for r in rows])
    return out


def statement(r, roles):
    who, to = r.choice(roles), r.choice(roles + ["PUBLIC"]) if r.random() < .8 else ", ".join(r.sample(roles, 2))
    k = r.random()
    if k < .12:
        return "RESET ROLE" if r.random() < .4 else f"SET ROLE {who}"
    if k < .24:
        a, b = r.sample(roles, 2) if r.random() < .95 else (who, who)
        w = r.choice(["", "", " WITH ADMIN OPTION", " WITH ADMIN TRUE, INHERIT FALSE", " WITH INHERIT FALSE", " WITH SET FALSE", " WITH ADMIN FALSE"])
        by = f" GRANTED BY {r.choice(roles + ['CURRENT_USER', 'CURRENT_ROLE'])}" if r.random() < .25 else ""
        if r.random() < .62:
            return f"GRANT {a} TO {b}{w}{by}"
        return f"REVOKE {r.choice(['', '', 'ADMIN OPTION FOR ', 'INHERIT OPTION FOR '])}{a} FROM {b}{by}{r.choice(['', ' CASCADE', ' RESTRICT'])}"
    kind = r.choice(["TABLE", "TABLE", "TABLE", "COLUMN", "SCHEMA", "FUNCTION", "TYPE", "SEQUENCE"])
    thing = r.choice(THINGS[kind])
    if k < .31:
        what = {"COLUMN": "TABLE"}.get(kind, kind)
        what = "VIEW" if thing == "rg.v" else what
        return f"ALTER {what} {thing} OWNER TO {who}"
    if k < .34:
        return r.choice([f"DROP OWNED BY {who}", f"REASSIGN OWNED BY {who} TO {r.choice(roles)}", f"DROP OWNED BY {who} CASCADE"])
    if k < .39:
        s = r.choice(["", " IN SCHEMA rg"])
        d, on = (f"GRANT {r.choice(['SELECT', 'ALL', 'INSERT'])} ON TABLES TO {to}", " WITH GRANT OPTION") if r.random() < .6 else (f"REVOKE {r.choice(['ALL', 'SELECT', 'GRANT OPTION FOR INSERT'])} ON TABLES FROM {to}", "")
        return f"ALTER DEFAULT PRIVILEGES{r.choice(['', ' FOR ROLE ' + who])}{s} {d}{on if r.random() < .3 else ''}"
    if k < .42:
        return r.choice(["DROP TABLE IF EXISTS rg.n; CREATE TABLE rg.n (i int)", "ALTER TABLE rg.t DROP COLUMN IF EXISTS z", "ALTER TABLE rg.t ADD COLUMN IF NOT EXISTS z int", "SAVEPOINT x; GRANT SELECT ON rg.t TO " + who + "; ROLLBACK TO x"])
    if kind == "SCHEMA" and r.random() < .6:
        kind, thing = "TABLE", "rg.t"
    p = r.sample(RIGHTS[kind][:-1] or RIGHTS[kind], min(r.choice([1, 1, 2]), max(1, len(RIGHTS[kind]) - 1))) if r.random() < .85 else [RIGHTS[kind][-1]]
    if kind == "COLUMN":
        p = [f"{x} ({r.choice(['i', 'j', 'i, j'])})" for x in p]
    p, on = ", ".join(p), f"ON {'TABLE' if kind == 'COLUMN' else kind} {thing}" if r.random() < .93 or kind != "TABLE" else f"ON ALL TABLES IN SCHEMA rg"
    by = f" GRANTED BY {r.choice([who, 'CURRENT_USER', 'CURRENT_ROLE'])}" if r.random() < .12 else ""
    if r.random() < .6:
        return f"GRANT {p} {on} TO {to}{' WITH GRANT OPTION' if r.random() < .6 and 'PUBLIC' not in to or r.random() < .04 else ''}{by}"
    return f"REVOKE {'GRANT OPTION FOR ' if r.random() < .3 else ''}{p} {on} FROM {to}{by}{r.choice(['', ' CASCADE', ' CASCADE', ' RESTRICT'])}"


def main(port, seed, secs, path):
    ports, end, cnt, bad = (int(os.environ["RANDOM_QUERIES_PG"]), port), time.time() + secs, collections.Counter(), []
    seen = set()
    db, roles = f"rings_{port}", [f"g{port}_{x}" for x in "abcde"]
    clean = [f"DROP DATABASE IF EXISTS {db} WITH (FORCE)"] + [f"DROP ROLE IF EXISTS {x}" for x in roles]
    n = 0
    while time.time() < end and len(bad) < int(os.environ.get('RINGS_FINDS', 6)):
        n += 1
        r = random.Random(f"{seed}-{n}")
        cs, done = [], []
        for p in ports:
            c = Conn(p)
            for q in clean + [f"CREATE DATABASE {db}"] + [f"CREATE ROLE {x}{r2}" for x, r2 in zip(roles, ["", "", "", " NOINHERIT", " CREATEROLE"])]:
                a = answer(c, q)[0]
                assert a == "ok", (p, q, a)
            c.s.close()
            c = Conn(p, db=db)
            for q in ["SET client_min_messages = error", f"GRANT CREATE ON DATABASE {db} TO PUBLIC", "CREATE SCHEMA rg", "CREATE SCHEMA rg2", "CREATE TABLE rg.t (i int, j int)", "CREATE TABLE rg.u (i int, j int)", "CREATE VIEW rg.v AS SELECT * FROM rg.t", "CREATE FUNCTION rg.f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
                      "CREATE TYPE rg.e AS ENUM ('a')", "CREATE SEQUENCE rg.s", f"ALTER TABLE rg.t OWNER TO {roles[0]}", f"ALTER SCHEMA rg OWNER TO {roles[1]}"]:
                a = answer(c, q)[0]
                assert a == "ok", (p, q, a)
            if n % 4:  # (Else a missing USAGE on the schema, which 18.6 asks for first, hides the rest.)
                answer(c, "GRANT USAGE, CREATE ON SCHEMA rg, rg2 TO PUBLIC")
            cs.append(c)
        for _ in range(45):
            q = statement(r, roles)
            done.append(q)
            cnt["queries"] += 1
            # (In a transaction: a statement the two differ in is undone on both, and the sequence goes on from one state.)
            try:
                for c in cs:
                    c.simple("BEGIN")
                a = [answer(c, q)[0] for c in cs]
                role, s = ["", ""], [[], []]
                if a[0] == a[1] == "ok":
                    role = [answer(c, "SELECT current_user")[1] for c in cs]
                    for c in cs:
                        c.simple("SAVEPOINT st; SET LOCAL ROLE NONE")
                    s = [state(c) for c in cs]
                    for c in cs:
                        c.simple("ROLLBACK TO st")
                same = a[0] == a[1] and role[0] == role[1] and s[0] == s[1]
                for c in cs:
                    c.simple("COMMIT" if same and a[0] == "ok" else "ROLLBACK")
            except Gone as x:
                bad.append(dict(bucket="crash", what="connection lost", sql="; ".join(done), got=repr(x)))
                break
            cnt["ok" if a[0] == "ok" else a[0][0]] += 1
            if same:
                continue
            done.pop()
            if q.startswith("DROP OWNED") and a[0] == a[1]:
                # (On purpose: ours takes every right the role has, as the documentation says; 18.6 leaves those the caller can't revoke.)
                cnt["drop owned"] += 1
                continue
            diff = [[x for x in p if x not in e] + ["| ours"] + [x for x in e if x not in p] for p, e in zip(*s) if p != e]
            what = re.sub(r"g\d+_[a-e]|PUBLIC", "R", q).replace("R, R", "R")
            key = (what.split(" ON ")[0].split(" (")[0] + re.sub(r".* ON (\w+).*", r" ON \1", what) if " ON " in what else what, str(a[0])[:60], str(a[1])[:60])
            if key in seen:
                cnt["seen"] += 1
                continue
            seen.add(key)
            text = a[0] != "ok" and a[1] != "ok" and a[0][0] == a[1][0]
            mine = lambda x: x.replace(f"g{port}_", "g_")
            bad.append(dict(bucket="text" if text else "damage", what=what[:80], sql=mine("; ".join(done + [q])), pg=mine(str(a[0])), got=mine(str(a[1]) + " " + str(diff[:3]))[:1500]))
        for c in cs:
            c.s.close()
    for p in ports:
        c = Conn(p)
        for q in clean:
            answer(c, q)
        c.s.close()
    with open(path, "a") as f:
        f.writelines(json.dumps(b) + "\n" for b in bad)
    print(json.dumps(dict(area="rings", sequences=n, counts=cnt)))


if __name__ == "__main__":
    main(int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), sys.argv[4])
