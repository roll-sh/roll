"""excl_grow.py <port> <rows..>: seconds of each write into tables with exclusion constraints, by the rows: is any quadratic"""
import sys, time; sys.dont_write_bytecode = True
from conn import Conn
P = int(sys.argv[1]); N = [int(x) for x in sys.argv[2:]]; c = Conn(P); LIM = 25
def q(s):
    t = time.time(); r = c.q(s, 60); return time.time() - t, next((x[:60] for x in (['ERR no answer'] if r is None else r) if x.startswith('ERR')), None)
q("SET client_min_messages = error; CREATE EXTENSION IF NOT EXISTS btree_gist"); q("CREATE DOMAIN dv AS varchar(30)"); q("CREATE COLLATION IF NOT EXISTS ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)"); q(f"SET statement_timeout = '{LIM}s'")
S = {'r &&': ('r int4range', 'int4range(i * 2, i * 2 + 1)', 'gist (r WITH &&)'), 'one k, r &&': ('k int, r int4range', '1, int4range(i * 2, i * 2 + 1)', 'gist (k WITH =, r WITH &&)'), 'many k, r &&': ('k int, r int4range', 'i % 100, int4range(i, i + 1)', 'gist (k WITH =, r WITH &&)'), 'one text, r &&': ('k text, r tstzrange', "'room', tstzrange(now() + i * interval '1 hour', now() + (i + 1) * interval '1 hour')", 'gist (k WITH =, r WITH &&)'),
 'one k, t =': ('k int, t text', "1, 't' || i", 'gist (k WITH =, t WITH =)'), 't =': ('t text', "'t' || i", 'gist (t WITH =)'), 'btree t =': ('t text', "'t' || i", 'btree (t WITH =)'), 'spgist r &&': ('r int8range', 'int8range(i::int8 * 1000000, i::int8 * 1000000 + 5)', 'spgist (r WITH &&)'), 'box &&': ('b box', 'box(point(i % 100 * 2, i / 100 * 2), point(i % 100 * 2 + 1, i / 100 * 2 + 1))', 'gist (b WITH &&)'), 'point ~=': ('p point', 'point(i, i)', 'gist (p WITH ~=)'), 'varchar =': ('t varchar(20)', "'t' || i", 'gist (t WITH =)'), 'one k, varchar =, r &&': ('k int, t varchar, r int4range', "1, 't' || i, int4range(1, 5)", 'gist (k WITH =, t WITH =, r WITH &&)'), 'char(9) =': ('t char(9)', "'t' || i", 'gist (t WITH =)'), 'bpchar =': ('t bpchar', "'t' || i", 'btree (t WITH =)'), 'numeric =': ('t numeric', 'i / 10.0', 'gist (t WITH =)'), 'domain =': ('t dv', "'t' || i", 'btree (t WITH =)'), 'name =': ('t name', "'t' || i", 'btree (t WITH =)'), 'long text, r &&': ('x text, r int4range', "(SELECT string_agg(md5(i::text || j), '') FROM generate_series(1, 90) j), int4range(i * 2, i * 2 + 1)", 'gist (r WITH &&)'), 'ci text =': ('t text COLLATE ci', "'t' || i", 'gist (t WITH =)'), 'spgist text =': ('t text', "'t' || i", 'spgist (t WITH =)')}
print(P, 'seconds at', N)
for name, (cols, vals, ex) in S.items():
    nm = [x.split()[0] for x in cols.split(', ')]; ops = {'INSERT .. SELECT': [], 'UPDATE every row': [], 'ADD CONSTRAINT': [], 'ADD COLUMN, volatile': [], 'ATTACH': [], 'rows one by one': []}; dead = set()
    for n in N:
        src = f"SELECT i, {vals} FROM generate_series(1, {n}) i"; ddl = f"CREATE TABLE t(id int, {cols})"; con = f"ALTER TABLE t ADD EXCLUDE USING {ex}"; k = nm[-1]; up = f"{k} = {k}"
        def run(op, pre, s):
            if op in dead: ops[op].append('-'); return
            for x in ["DROP TABLE IF EXISTS t, pt CASCADE"] + pre: d, e = q(x); assert not e, (name, op, x[:100], e)
            d, e = q(s); ops[op].append(f'{d:.2f}' if not e else e[4:40]); (d > LIM / 3 or e) and dead.add(op)
        run('INSERT .. SELECT', [ddl, con], f"INSERT INTO t {src}"); run('UPDATE every row', [ddl, f"INSERT INTO t {src}", con], f"UPDATE t SET {up}"); run('ADD CONSTRAINT', [ddl, f"INSERT INTO t {src}"], con); run('ADD COLUMN, volatile', [ddl, f"INSERT INTO t {src}", con], "ALTER TABLE t ADD z float8 DEFAULT random()")
        if 'one k' in name: run('ATTACH', [f"CREATE TABLE pt(id int, {cols}, EXCLUDE USING {ex}) PARTITION BY LIST (k)", ddl, f"INSERT INTO t {src}"], "ALTER TABLE pt ATTACH PARTITION t FOR VALUES IN (1)")
        if n <= 4000: run('rows one by one', [ddl, con], "DO $$ BEGIN FOR j IN 1.." + str(n) + " LOOP INSERT INTO t SELECT i, " + vals + " FROM generate_series(j, j) i; END LOOP; END $$")
    print(f'{name:16}', ' | '.join(f"{o}: {' '.join(v)}" for o, v in ops.items() if v), flush=True)
