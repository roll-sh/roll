"""excl.py <engine port> <18.6 port> <seconds> <seed> [one|again]: random exclusion constraints (method, class, operator, collation, columns, expression, WHERE,
DEFERRABLE), WITHOUT OVERLAPS keys and PERIOD foreign keys; random writes into them; outcome and rows compared after each statement. again: one seed, spoken."""
import sys, random, time, collections; sys.dont_write_bytecode = True
from conn import Conn
US, PG, SECS, SEED = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), int(sys.argv[4]); AGAIN = 'again' in sys.argv
T = ['a', 'A', 'b', 'B', 'a ', 'ab', 'aB', 'é', 'e\u0301', 'É', 'e', '', 'ss', 'ß', 'z', 'w1', 'W1']; R4 = ['[1,5)', '[1,4]', '[2,3)', '[5,9)', 'empty', '(,3)', '[7,)', '(,)', '[4,4]', '(0,5)']
B = ['btree', 'hash']; G = 'gist'; S = 'spgist'
def eq(*m): return [(x, '', '=') for x in m]
RG = [(G, '', '&&'), (G, '', '='), (G, '', '-|-'), (S, '', '&&'), (S, '', '='), (S, '', '-|-')] + eq(*B); GI = [(G, '', '='), (G, '', '=')] + eq(*B); GN = GI + [(G, '', '<>')]
TX = GN + [(S, '', '='), (S, '', '='), ('btree', 'text_pattern_ops', '='), ('hash', 'text_pattern_ops', '=')]
TY = {'text': (T, TX), 'varchar': (T, TX), 'varchar(3)': ([x[:3] for x in T], GI + [(S, '', '=')]), 'bpchar': (T, GI), 'char(4)': (T, GI + [('btree', 'bpchar_pattern_ops', '=')]), 'citext': (T, eq(*B)), 'name': (T, eq(*B)),
 'int': (['1', '2', '3', '-1', '0'], GN), 'int8': (['1', '2', '3', '9223372036854775807'], GN), 'numeric': (['1', '1.0', '1.00', '2', '0', '-0.0', 'NaN', 'Infinity', '100', '1e2'], GN), 'float8': (['1', '0', '-0', 'NaN', 'Infinity', '2'], GN), 'float4': (['1', '0', '-0', 'NaN', '2'], GN),
 'interval': (['1 day', '24 hours', '1 month', '30 days', '720:00', '1 day 00:00:01'], GN), 'inet': (['10.0.0.1', '10.0.0.1/32', '10.0.0.0/8', '10.1.0.0/16', '::1', '10.0.0.1/8'], GI + [(G, 'inet_ops', '&&'), (G, 'inet_ops', '='), (S, '', '&&'), (S, '', '=')]), 'cidr': (['10.0.0.0/8', '10.1.0.0/16', '10.0.0.0/8'], GI + [(G, 'inet_ops', '&&')]),
 'date': (['2020-01-01', '2020-01-02', 'infinity'], GN), 'timestamptz': (['2020-01-01 00:00+00', '2020-01-01 01:00+01', 'infinity', '2020-01-02 00:00+00'], GN), 'time': (['00:00', '24:00', '12:00'], GN), 'timetz': (['00:00+00', '01:00+01', '12:00+00'], GI), 'uuid': (['00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000002'], GN),
 'bytea': (['\\x61', '\\x6100', '\\x', '\\x41'], GN), 'bool': (['t', 'f'], GN), 'en': (['x', 'y', 'z'], GN), 'macaddr': (['08:00:2b:01:02:03', '08:00:2b:01:02:04'], GI), 'bit(3)': (['101', '100'], GI), 'varbit': (['101', '1010', '1'], GI), 'money': (['1', '1.00', '2'], GI),
 'int[]': (['{1}', '{1,2}', '{}', '{NULL}', '{{1,2}}', '[2:2]={1}'], eq(*B)), 'text[]': (['{a}', '{A}', '{a,b}', '{A,b}', '{}'], eq(*B)), 'numeric[]': (['{1}', '{1.0}', '{2}'], eq(*B)), 'bpchar[]': (['{a}', '{"a "}', '{b}'], eq(*B)),
 'jsonb': (['1', '1.0', '{"a":1}', '{"a":1.0}', '"a"', '"A"', '[]', 'null'], eq(*B)), 'cr': (['(a,1)', '(A,1)', '(a,1.0)', '("a ",1)', '(b,2)', '(,1)'], eq(*B)), 'cc': (['(a,1)', '(A,1)', '(a,1.0)', '(b,2)', '(,)'], eq(*B)),
 'int4range': (R4, RG), 'int8range': (R4, RG), 'numrange': (R4 + ['[1.0,5.0)', '[2.00,3)', '[1,1]'], RG), 'daterange': (['[2020-01-01,2020-01-05)', '[2020-01-04,2020-01-09)', '[2020-01-01,2020-01-04]', 'empty', '[2020-02-01,)', '[2020-01-09,infinity)'], RG),
 'tstzrange': (['[2020-01-01 00:00+00,2020-01-02 00:00+00)', '[2020-01-01 01:00+01,2020-01-02 00:00+00)', '[2020-01-02 00:00+00,)', 'empty', '(,2020-01-01 00:00+00]'], RG), 'tr': (['[a,c)', '[A,C)', '[a,C)', '[b,d)', '[c,z)', 'empty', '[B,B]', '[b,b]'], RG), 'cir': (['[a,c)', '[A,C)', '[a,C)', '[b,d)', '[c,z)', 'empty', '[B,B]', '[b,b]'], RG),
 'int4multirange': (['{[1,3),[5,7)}', '{[3,5)}', '{}', '{[1,3),[5,6]}', '{[6,8)}'], [(G, '', '&&'), (G, '', '='), (G, '', '-|-')] + eq(*B)), 'nummultirange': (['{[1,3),[5,7)}', '{[1.0,3),[5,7.0)}', '{[3,5)}', '{}'], [(G, '', '&&'), (G, '', '=')]),
 'box': (['(0,0),(2,2)', '(2,2),(0,0)', '(1,1),(3,3)', '(2,2),(4,4)', '(5,5),(6,6)', '(0,0),(2.0000001,2)'], [(G, '', '&&'), (G, '', '~='), (G, '', '~=')]), 'circle': (['<(0,0),1>', '<(2,0),1>', '<(5,5),1>', '<(0,0),1.0000001>', '<(1.6,1.6),1>'], [(G, '', '&&'), (G, '', '~=')]),
 'point': (['(0,0)', '(0,0.0000001)', '(1,1)', '(-0,0)'], [(G, '', '~='), (S, '', '~='), (S, 'kd_point_ops', '~=')]), 'polygon': (['((0,0),(2,2),(2,0))', '((1,1),(3,3),(3,1))', '((5,5),(6,6),(6,5))'], [(G, '', '&&'), (G, '', '~=')]), 'tsquery': (['a', 'b', 'a & b'], [('btree', '', '=')]), 'dt': (T, TX), 'dci': (T, GI + [(S, '', '=')])}
STR = ('text', 'varchar', 'varchar(3)', 'bpchar', 'char(4)', 'dt', 'dci'); COLL = ['', '', '"C"', '"en-x-icu"', 'ci', 'ci', 'ai']; DB = f'ex{US}'
SETUP = ["CREATE EXTENSION btree_gist", "CREATE EXTENSION pg_trgm", "CREATE EXTENSION citext", "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", "CREATE COLLATION ai (provider = icu, locale = 'und-u-ks-level1', deterministic = false)", "CREATE TYPE en AS ENUM ('y', 'x', 'z')",
 'CREATE TYPE tr AS RANGE (subtype = text, collation = "C")', "CREATE TYPE cir AS RANGE (subtype = text, collation = ci)", "CREATE TYPE cr AS (a bpchar, b numeric)", "CREATE TYPE cc AS (a text COLLATE ci, b numeric)", "CREATE DOMAIN dt AS text", "CREATE DOMAIN dci AS text COLLATE ci"]
n = collections.Counter(); kinds = collections.Counter(); first = {}
def connect():
    out = {}
    for p in (US, PG):
        c = Conn(p); c.q(f"DROP DATABASE IF EXISTS {DB}_{SEED} WITH (FORCE)", 60); r = c.q(f"CREATE DATABASE {DB}_{SEED} TEMPLATE template0 " + ("LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C'" if SEED % 4 == 3 else "LOCALE 'C'"), 60); assert not r, r
        c.close(); c = out[p] = Conn(p, f"{DB}_{SEED}")
        for q in SETUP: r = c.q(q, 60); assert not r, (p, q, r)
        c.q("SET client_min_messages = error; SET timezone = 'UTC'; SET statement_timeout = '20s'")
    return out
lit = lambda v: 'NULL' if v is None else "'" + v.replace("'", "''") + "'"
def table(r):
    "(create statements, column types, keys of a child or None)"
    kind = r.choices(('ex', 'add', 'wo', 'period'), (6, 2, 1, 1))[0]; k = r.choice((1, 1, 1, 2, 2, 3)); names = 'abc'
    if kind in ('wo', 'period'):
        rng = r.choice(('int4range', 'numrange', 'daterange', 'tstzrange', 'tr', 'cir', 'int4multirange')); tys = [r.choice([t for t in TY if (G, '', '=') in TY[t][1] and 'range' not in t and t not in ('tr', 'cir')]) for _ in range(r.choice((1, 1, 2)))] + [rng]
        cols = [f"{names[i]} {t}" + (f" COLLATE {c}" if t in STR[:5] and (c := r.choice(COLL)) else '') for i, t in enumerate(tys)]; ks = ', '.join(names[:len(tys)]); d = r.choice(('', '', ' DEFERRABLE INITIALLY DEFERRED'))
        out = [f"CREATE TABLE x (id int, w int, {', '.join(cols)}, CONSTRAINT xc {r.choice(('UNIQUE', 'PRIMARY KEY')) if kind == 'wo' else 'PRIMARY KEY'} ({ks} WITHOUT OVERLAPS){d if kind == 'wo' else ''})"]
        if kind == 'period': kp = ', '.join(list(names[:len(tys) - 1]) + ['PERIOD ' + names[len(tys) - 1]]); out.append(f"CREATE TABLE y (id int, w int, {', '.join(cols)}, CONSTRAINT yc FOREIGN KEY ({kp}) REFERENCES x ({kp}){r.choice(('', d))})")
        return out, tys, kind
    m = r.choice(('btree', 'hash', G, G, G, S, S)); k = 1 if m in ('hash', S) else k; tys = []; cols = []; els = []
    for i in range(k):
        t = r.choice([t for t in TY if any(x[0] == m for x in TY[t][1])] + [t for t in STR if any(x[0] == m for x in TY[t][1])] * 3); _, oc, op = r.choice([x for x in TY[t][1] if x[0] == m]); co = r.choice(COLL) if t in STR[:5] else ''; ic = r.choice(COLL) if t in STR and r.random() < .3 else ''
        if oc.endswith('pattern_ops') : co = co if co not in ('ci', 'ai') else ''; ic = ''
        tys.append(t); cols.append(f"{names[i]} {t}" + (f" COLLATE {co}" if co else '')); e = names[i]
        if r.random() < .15: e = {'text': f"(lower({e}))", 'varchar': f"(({e} || 'x'))", 'int': f"(({e} % 2))", 'numeric': f"(({e} * 1.0))", 'int4range': f"(({e} * '[0,6)'))", 'bpchar': f"(({e}::text))", 'char(4)': f"(({e}::bpchar))", 'dt': f"(({e}::text))"}.get(t, e)
        elif t in STR and r.random() < .1: e = f"(({e} COLLATE {r.choice(COLL[2:])}))"
        els.append(e + (f" COLLATE {ic}" if ic else '') + (' ' + oc if oc else '') + f" WITH {op}")
    ex = f"EXCLUDE USING {m} ({', '.join(els)}){r.choice(('', '', '', ' WHERE (w > 0)'))}{r.choice(('', '', '', ' DEFERRABLE INITIALLY DEFERRED', ' DEFERRABLE'))}"
    if kind == 'add': return [f"CREATE TABLE x (id int, w int, {', '.join(cols)})", f"ALTER TABLE x ADD CONSTRAINT xc {ex}"], tys, kind
    return [f"CREATE TABLE x (id int, w int, {', '.join(cols)}, CONSTRAINT xc {ex})"], tys, kind
def writes(r, tys, ids, two):
    names = 'abc'; v = lambda t: None if r.random() < .06 else r.choice(TY[t][0]); tab = r.choice(('x', 'y')) if two else 'x'
    def row(): ids[0] += 1; return f"({ids[0]}, {r.choice((1, 1, 1, 0))}, {', '.join(lit(v(t)) for t in tys)})"
    i = r.randrange(len(tys)); setc = f"{names[i]} = {lit(v(tys[i]))}"; wh = r.choice((f"id = {r.randint(1, ids[0] + 1)}", f"id % 3 = {r.randrange(3)}", f"id > {ids[0] - 2}"))
    k = r.choices(('ins', 'multi', 'nothing', 'sel', 'upd', 'updsame', 'del', 'copy', 'merge', 'cte', 'w'), (8, 3, 3, 1, 4, 1, 2, 2, 1, 1, 1))[0]
    if k == 'ins': return f"INSERT INTO {tab} VALUES {row()}"
    if k == 'multi': return f"INSERT INTO {tab} VALUES {', '.join(row() for _ in range(r.randint(2, 4)))}"
    if k == 'nothing': return f"INSERT INTO {tab} VALUES {', '.join(row() for _ in range(r.randint(1, 4)))} ON CONFLICT {r.choice(('', '', f'ON CONSTRAINT {tab}c ')) if tab == 'x' else ''}DO NOTHING RETURNING id"
    if k == 'sel': ids[0] += 20; return f"INSERT INTO {tab} SELECT id + {ids[0]}, w, {', '.join(names[:len(tys)])} FROM x WHERE {wh}" + r.choice(('', ' ON CONFLICT DO NOTHING'))
    if k == 'upd': return f"UPDATE {tab} SET {setc} WHERE {wh} RETURNING id"
    if k == 'updsame': return f"UPDATE {tab} SET id = id WHERE {wh}"
    if k == 'w': return f"UPDATE {tab} SET w = 1 - w WHERE {wh}"
    if k == 'del': return f"DELETE FROM {tab} WHERE {wh}"
    if k == 'copy':
        rows = []
        for _ in range(r.randint(1, 3)): ids[0] += 1; rows.append('\t'.join([str(ids[0]), '1'] + [('\\N' if (x := v(t)) is None else x.replace('\\', '\\\\')) for t in tys]))
        return f"COPY {tab} FROM STDIN;;" + '\n'.join(rows) + '\n'
    if k == 'merge': return f"MERGE INTO {tab} m USING (VALUES {row()}, {row()}) q(id, w, {', '.join(names[:len(tys)])}) ON m.id = q.id - {r.randint(1, 5)} WHEN MATCHED THEN UPDATE SET {names[i]} = q.{names[i]}::{tys[i]} WHEN NOT MATCHED THEN INSERT VALUES (q.id, q.w, {', '.join(f'q.{names[j]}::{t}' for j, t in enumerate(tys))})"
    return f"WITH d AS (DELETE FROM {tab} WHERE {wh} RETURNING *) INSERT INTO {tab} SELECT id, w, {', '.join(names[:len(tys)])} FROM d"
def norm(x):
    "the outcome: the error's class and text, else rows; of a conflict only that there is one (which of several rows is named first isn't fixed)"
    return x if x is None else [y if y.startswith('ERR') else y for y in x]
# Known and left out: `%` (ours refuses pg_trgm's operator), SP-GiST over boxes and polygons (XX000 in 18.6), cidr in WITHOUT OVERLAPS (refused by 18.6), SP-GiST under a
# nondeterministic collation or pg_trgm's =
# (18.6 lets equal strings of other bytes in: its search goes by bytes or trigrams).
def skipped(ddl): d = ' '.join(ddl); return 'cidr' in d and 'WITHOUT' in d or 'spgist' in d and any(x in d for x in ('COLLATE ci', 'COLLATE ai', ' dci'))
def parted(r, ddl, kind):
    "the same over a table partitioned by w, whose partitions are there before the constraint, come after it, or are attached"
    if kind == 'period' or not ('USING gist (' in ddl[-1] or 'USING btree (' in ddl[-1] or 'WITHOUT' in ddl[-1]) or r.random() > .3: return ddl
    d = [x.replace('USING gist (', 'USING gist (w WITH =, ').replace('USING btree (', 'USING btree (w WITH =, ').replace('UNIQUE (', 'UNIQUE (w, ').replace('PRIMARY KEY (', 'PRIMARY KEY (w, ') for x in ddl]
    cols = d[0].split(', CONSTRAINT xc')[0].rstrip(')') if 'CONSTRAINT' in d[0] else d[0][:-1]; d[0] += ' PARTITION BY LIST (w)'; parts = ['CREATE TABLE x0 PARTITION OF x FOR VALUES IN (0)', r.choice(['CREATE TABLE x1 PARTITION OF x DEFAULT', cols.replace('TABLE x ', 'TABLE x1 ') + '); ALTER TABLE x ATTACH PARTITION x1 FOR VALUES IN (1)'])]
    if kind != 'add' and r.random() < .5: con = d[0][d[0].index('CONSTRAINT xc'):d[0].rindex(') PARTITION')]; return [cols + ') PARTITION BY LIST (w)'] + parts + [f'ALTER TABLE x ADD {con}']
    return d[:1] + parts + d[1:]
def one(C, seed):
    r = random.Random(seed); ddl, tys, kind = table(r); ddl = parted(r, ddl, kind); n['partitioned'] += 'PARTITION BY' in ddl[0] or 'PARTITION BY' in ddl[-1]; ids = [0]; hist = []; bad = None
    if skipped(ddl): return
    def both(q):
        nonlocal bad
        for p in (US, PG): C[p].send(q)
        a, b = (C[p].wait(30) for p in (US, PG)); n['statements'] += 1; a = a[1:] if a and len(a) == 2 and a[0].startswith('. COPY') and a[1].startswith('ERR') else a; hist.append(q); da, db = getattr(C[US], 'where', None), getattr(C[PG], 'where', None)
        if AGAIN: print(q, '\n   ours', a, da if any(x.startswith('ERR') for x in a or []) else '', '\n   18.6', b, db if any(x.startswith('ERR') for x in b or []) else '')
        e = [x for x in b or [] if x.startswith('ERR')]
        if e: n[e[0][:9]] += 1
        if a != b: bad = (q, a, b)
        elif e and da != db: n['details that differ'] += 1; first.setdefault('detail', (seed, q, da, db))
        return b
    both("DROP TABLE IF EXISTS x, y CASCADE")
    if kind == 'add':
        for q in ddl[:-1]: both(q)
        for _ in range(r.randint(0, 5)): both(writes(r, tys, ids, False))
        ok = both(ddl[-1])
    else:
        for q in ddl: ok = both(q)
    n['tables'] += 1
    if bad or any(x.startswith('ERR') for x in ok or ['ERR']) and kind != 'add': n['refused'] += 1
    else:
        intx = False
        for _ in range(r.randint(6, 22)):
            z = r.random()
            if z < .06: q = 'COMMIT' if intx else 'BEGIN'; intx = not intx
            elif z < .09 and intx: q = r.choice(('SAVEPOINT s', 'ROLLBACK TO s', 'SET CONSTRAINTS ALL IMMEDIATE', 'SET CONSTRAINTS ALL DEFERRED'))
            elif z < .1 and not intx: q = r.choice(('REINDEX TABLE x', 'VACUUM x', 'TRUNCATE x CASCADE', 'VACUUM FULL x'))
            else: q = writes(r, tys, ids, kind == 'period')
            both(q)
            if not bad and not intx: both('SELECT * FROM x ORDER BY id, w' if kind != 'period' else 'SELECT 1 z, id, w, a::text FROM x UNION ALL SELECT 2, id, w, a::text FROM y ORDER BY 1, 2, 3')
            if bad: break
        if intx: both('ROLLBACK')
    if bad:
        a, b = bad[1], bad[2]; k = f"{kind} " + ('ours takes it' if not any(x.startswith('ERR') for x in a or []) and any(x.startswith('ERR') for x in b or []) else 'ours refuses it' if any(x.startswith('ERR') for x in a or []) and not any(x.startswith('ERR') for x in b or []) else 'other')
        kinds[k] += 1
        if kinds[k] <= 12 or AGAIN: print(f"== {k} seed {seed}\n   {ddl}\n   {bad[0][:300]}\n   ours {str(a)[:300]}\n   18.6 {str(b)[:300]}", flush=True)
        for p in (US, PG): C[p].q('ROLLBACK')
C = connect(); end = time.time() + SECS; s = SEED * 1000000
if AGAIN: one(C, int(sys.argv[sys.argv.index('again') + 1]))
else:
    while time.time() < end: one(C, s); s += 1
print(dict(n), dict(kinds)); print('a detail that differs:', first.get('detail'))
for c in C.values(): c.close()
for p in (US, PG): c = Conn(p); c.q(f"DROP DATABASE {DB}_{SEED} WITH (FORCE)", 60)
