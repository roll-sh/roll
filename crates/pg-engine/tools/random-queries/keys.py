#!/usr/bin/env python3
"""Foreign keys over every kind of key (area `keys`): keys.py <engine port> <first seed> <seconds> <out.jsonl>

One or two key columns of any type that has values which are equal and not the same, or an order that isn't their bytes' (char(n),
collations, also one that takes 'a' for 'A', enums with labels added later, numerics, intervals, inet, arrays, ranges, domains), the
child's type or collation sometimes another one; indexes of every shape on both sides, none, or one made and dropped meanwhile;
every action; parents and children partitioned. After each step the rows of both, as they are written, on both servers
(owners.py's loop). Agent 370's fkgen.py had the idea."""
import random

import owners

CI = 'text COLLATE nd'
# A type, its values in groups of equal ones, whether it can be hashed, and types it can refer to.
TYPES = {
    "char(4)": [["'de'", "'de  '"], ["'at'"], ["'hung'"], ["''"], ["'a'", "'a '"]], "bpchar": [["'a'", "'a  '"], ["'b '", "'b'"], ["'cc'"], ["''", "' '"]], "varchar(5)": [["'a'"], ["'a '"], ["'B'"], ["'b'"], ["''"]], "text": [["'a'"], ["'B'"], ["'b'"], ["'é'"], ["''"]],
    'text COLLATE "en-x-icu"': [["'a'"], ["'B'"], ["'A'"], ["'b'"], ["'é'"], ["'z'"]], CI: [["'a'", "'A'", "'á'"], ["'B'", "'b'"], ["'c'", "'C'"], ["'z'"]], "char(3) COLLATE nd": [["'a'", "'A '", "'A'"], ["'b'", "'B'"], ["'c'"]], 'name': [["'a'"], ["'B'"], ["'b'"]],
    "en": [["'c'"], ["'a'"], ["'b'"], ["'zz'"]], "numeric": [["1", "1.0", "1.00"], ["2", "2.0"], ["10", "1e1"], ["-1"], ["'NaN'"]], "numeric(6,2)": [["1"], ["2.5"], ["10"], ["-1"]], "float8": [["0", "'-0'"], ["1.5"], ["-2"], ["'NaN'"], ["'Infinity'"]], "float4": [["0", "'-0'"], ["1.5"], ["-2"]],
    "int": [["1"], ["2"], ["10"], ["-1"]], "bigint": [["1"], ["2"], ["10"], ["-1"], ["5000000000"]], "smallint": [["1"], ["2"], ["10"], ["-1"]], "interval": [["'1 mon'", "'30 days'", "'720:00'"], ["'1 day'", "'24:00'"], ["'0'"], ["'-1 day'"]], "timetz": [["'10:00+00'"], ["'11:00+01'"], ["'12:00+00'"]],
    "date": [["'2024-01-01'"], ["'2023-05-05'"], ["'infinity'"]], "timestamptz": [["'2024-01-01 00:00+00'", "'2024-01-01 01:00+01'"], ["'2023-05-05 00:00+00'"]], "inet": [["'10.0.0.1'"], ["'10.0.0.0/8'"], ["'::1'"], ["'9.0.0.0/8'"]], "cidr": [["'10.0.0.0/8'"], ["'9.0.0.0/8'"], ["'::/0'"]], "uuid": [["'00000000-0000-0000-0000-000000000001'"], ["'a0000000-0000-0000-0000-000000000001'", "'A0000000-0000-0000-0000-000000000001'"]],
    "int[]": [["'{1,2}'"], ["'{1}'"], ["'{}'"], ["'{2}'"], ["'{1,NULL}'"]], "numeric[]": [["'{1,2}'", "'{1.0,2.00}'"], ["'{1}'", "'{1.0}'"], ["'{3}'"]], "text[]": [["'{a}'"], ["'{B}'"], ["'{b}'"]], "bool": [["true"], ["false"]], "bytea": [["'\\x01'"], ["'\\x'"], ["'\\xff'"]], "oid": [["1"], ["3000000000"], ["2"]],
    "int4range": [["'[1,3)'", "'[1,2]'"], ["'empty'"], ["'[2,9)'"]], "numrange": [["'[1,3)'", "'[1.0,3.00)'"], ["'empty'"], ["'[2,9)'"]], "dn": [["1", "1.0"], ["2", "2.00"], ["30"]], "dt": [["'a'"], ["'B'"], ["'b'"]], '"char"': [["'a'"], ["'B'"]], "pr": [["'(1,a)'", "'(1.0,a)'"], ["'(2,B)'"], ["'(2,b)'"]],
    "bit(3)": [["'101'"], ["'001'"]], "money": [["1"], ["2.5"]], "macaddr": [["'08:00:2b:01:02:03'"], ["'00:00:2b:01:02:03'"]], "jsonb": [["'1'", "'1.0'"], ["'{\"a\": 1}'", "'{\"a\": 1.0}'"], ["'[]'"]],
}
OTHER = {"int": ["bigint", "smallint"], "bigint": ["int"], "smallint": ["int", "bigint"], "text": ["varchar(5)", 'text COLLATE "en-x-icu"', "name", "dt"], "varchar(5)": ["text"], 'text COLLATE "en-x-icu"': ["text"], "numeric": ["int", "bigint", "numeric(6,2)", "dn"], "numeric(6,2)": ["numeric"], "float8": ["float4"], "bpchar": ["char(4)"],
         "char(4)": ["bpchar"], "date": ["timestamptz"], "dn": ["numeric"], CI: ["text"]}
SETUP = ["CREATE COLLATION nd (provider = icu, locale = 'und-u-ks-level1', deterministic = false)", "CREATE TYPE en AS ENUM ('c', 'b')", "ALTER TYPE en ADD VALUE 'a' BEFORE 'c'", "ALTER TYPE en ADD VALUE 'zz' BEFORE 'b'", "CREATE DOMAIN dn AS numeric", "CREATE DOMAIN dt AS text", "CREATE TYPE pr AS (n numeric, t text)"]
STATE = "RESET enable_seqscan; SELECT 'pa', x::text FROM pa x UNION ALL SELECT 'ch', x::text FROM ch x ORDER BY 1, 2"
ACTIONS = ["CASCADE", "CASCADE", "SET NULL", "SET DEFAULT", "NO ACTION", "RESTRICT"]


class Plan:
    def __init__(s, r):
        s.r, s.n, s.k = r, 0, 100

    def val(s, j, side=0):
        """A value of key column j, as the parent's type (0) or the child's (1)."""
        vs = TYPES[s.p[j]]
        if s.c[j] != s.p[j] and side and s.r.random() < .6:
            vs = TYPES[s.c[j]]
        return s.r.choice(s.r.choice(vs))

    def index(s, t):
        """An index on table t's keys (column names: k0, k1)."""
        r, ks = s.r, [f"k{j}" for j in range(len(s.p))]
        r.shuffle(ks)
        s.n += 1
        one = ks[0]
        shape = r.choice([", ".join(ks), ", ".join(ks), one, f"{one} DESC", f"{one} DESC NULLS LAST, n", f"n, {one}", f"{one}, n", f"{one}) INCLUDE (n", f"{one}) WHERE ({one} IS NOT NULL", "HASH"])
        return f"CREATE INDEX x{s.n} ON {t} " + (f"USING hash ({one})" if shape == "HASH" else f"({shape})")

    def fk(s, extra=""):
        ks = ", ".join(f"k{j}" for j in range(len(s.p)))
        r = s.r
        return f"FOREIGN KEY ({ks}) REFERENCES pa ({ks}){' MATCH FULL' if len(s.p) > 1 and r.random() < .2 else ''} ON DELETE {r.choice(ACTIONS)} ON UPDATE {r.choice(ACTIONS)}{r.choice(['', '', '', ' DEFERRABLE INITIALLY DEFERRED'])}{extra}"

    def schema(s):
        r = s.r
        s.p = [r.choice([*TYPES]) for _ in range(r.choice([1, 1, 1, 2]))]
        s.c = [r.choice(OTHER[t]) if t in OTHER and r.random() < .35 else t for t in s.p]
        ks = ", ".join(f"k{j}" for j in range(len(s.p)))
        # (An enum's hash is its label's oid, another one on each server; bit and money have none.)
        hashed = s.p[0] not in ("en", "bit(3)", "money")
        part = lambda c: r.choice(["", "", "", "", f" PARTITION BY HASH ({c})" if hashed else "", f" PARTITION BY RANGE ({c})"])
        o = list(SETUP)
        for t, ty, key in (("pa", s.p, f", {r.choice(['PRIMARY KEY', 'UNIQUE'])} ({ks})"), ("ch", s.c, "")):
            by = part("k0")
            o.append(f"CREATE TABLE {t} (" + ", ".join(f"k{j} {x}" for j, x in enumerate(ty)) + f", n int{key}){by}")
            if "HASH" in by:
                o += [f"CREATE TABLE {t}{i} PARTITION OF {t} FOR VALUES WITH (MODULUS 2, REMAINDER {i})" for i in (0, 1)]
            elif by:
                v = s.val(0, int(t == "ch"))
                o += [f"CREATE TABLE {t}0 PARTITION OF {t} FOR VALUES FROM (MINVALUE) TO ({v})", f"CREATE TABLE {t}1 PARTITION OF {t} DEFAULT"]
        o += [s.index("ch") for _ in range(r.choice([0, 1, 1, 2]))]
        if r.random() < .85:
            o.append(f"ALTER TABLE ch ADD CONSTRAINT f0 {s.fk()}")
        for t, side in (("pa", 0), ("ch", 1)):
            o += [f"INSERT INTO {t} VALUES ({', '.join(s.val(j, side) if side == 0 or r.random() < .9 else 'NULL' for j in range(len(s.p)))}, {i}){' ON CONFLICT DO NOTHING' if side == 0 else ''}" for i in range(r.choice([3, 6]) * (side + 1))]
        return o + (["ANALYZE pa", "ANALYZE ch"] if r.random() < .3 else [])

    def step(s):
        r, x = s.r, s.r.random()
        s.k += 1
        J = range(len(s.p))
        row = lambda side: ", ".join(s.val(j, side) if side == 0 or r.random() < .92 else "NULL" for j in J)
        is_ = lambda side: " AND ".join(f"k{j} = {s.val(j, side)}" for j in J if j == 0 or r.random() < .5)
        j = r.choice(J)
        pre = ["SET enable_seqscan = off"] if r.random() < .3 else []
        back = r.choice(["", "", " RETURNING *"])
        one = lambda: r.choice([f"INSERT INTO pa VALUES ({row(0)}, {s.k}) ON CONFLICT DO NOTHING", f"INSERT INTO ch VALUES ({row(1)}, {s.k}){back}", f"INSERT INTO ch VALUES ({row(1)}, {s.k}){back}", f"DELETE FROM pa WHERE {is_(0)}{back}", f"DELETE FROM pa WHERE {is_(0)}{back}", f"UPDATE pa SET k{j} = {s.val(j)} WHERE {is_(0)}{back}",
                                f"UPDATE pa SET k{j} = {s.val(j)} WHERE {is_(0)}{back}", f"UPDATE ch SET k{j} = {s.val(j, 1)} WHERE n % 3 = {s.k % 3}{back}", f"UPDATE ch SET k{j} = {s.val(j, 1)} WHERE {is_(1)}{back}", f"DELETE FROM ch WHERE {is_(1)}{back}",
                                f"INSERT INTO pa VALUES ({row(0)}, {s.k}) ON CONFLICT ({', '.join(f'k{i}' for i in J)}) DO UPDATE SET k{j} = excluded.k{j}, n = {s.k}{back}"])
        if x < .60:
            return pre + [one()]
        if x < .72:
            return pre + [f"SELECT * FROM ch WHERE {is_(1)}", f"SELECT pa.n, ch.n FROM pa JOIN ch ON {' AND '.join(f'pa.k{i} = ch.k{i}' for i in J)}", f"SELECT n FROM ch WHERE NOT EXISTS (SELECT 1 FROM pa WHERE {' AND '.join(f'pa.k{i} = ch.k{i}' for i in J)})"]
        if x < .84:
            return pre + ["BEGIN", one(), one(), r.choice(["SET CONSTRAINTS ALL IMMEDIATE", one(), "SAVEPOINT a"]), one(), r.choice(["COMMIT", "COMMIT", "ROLLBACK"])]
        if x < .90:
            return [s.index(r.choice(["ch", "ch", "pa"]))]
        if x < .93:
            return [f"DROP INDEX IF EXISTS x{r.randint(1, max(1, s.n))}"]
        return [r.choice(["ALTER TABLE ch DROP CONSTRAINT IF EXISTS f0", f"ALTER TABLE ch ADD CONSTRAINT f0 {s.fk()}", f"ALTER TABLE ch ADD CONSTRAINT f0 {s.fk(r.choice(['', ' NOT VALID']))}", "ALTER TABLE ch VALIDATE CONSTRAINT f0", "REINDEX TABLE ch", "REINDEX TABLE pa", "VACUUM ch", "ANALYZE ch"])]


if __name__ == "__main__":
    owners.main("keys", Plan, STATE, "RESET enable_seqscan", exact=True)
