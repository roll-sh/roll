#!/usr/bin/env python3
"""Every pair of DDL statements in two sessions, on any server: what the second one does (goes on,
waits, fails) while the first one's transaction is open, and the catalog the two leave.

    tools/ddl-pairs.py run <port> <out> [group ...]        # s1: BEGIN; A   s2: B   s1: COMMIT
    tools/ddl-pairs.py run --serial <port> <out> [...]     # A committed before B: the serial states
    tools/ddl-pairs.py diff <reference> <out>              # where the outcomes differ, by kind
    tools/ddl-pairs.py lost <out> <serial>                 # pairs that both succeed and end in the
                                                           # state of neither A;B nor B;A

It connects to 127.0.0.1:<port> as postgres without a password, in 10 processes of their own
databases (`ddlp*`) and roles (`ro1_0`...), which it drops first and last. <out> has a line per pair,
`group | A | B | outcome`; <out>.st the states. 10,655 pairs: 2.5 minutes on PostgreSQL 18.6. A change
of what DDL locks runs `run` on both, then `diff`; then `run --serial` on the engine and `lost`.
tests/ddl_pairs.rs holds 635 of the pairs for good. Compare states of one server only: they show what
the servers differ in anyway.
"""
import collections, os, re, select, socket, struct, subprocess, sys, time

SHARDS = 10
SETUP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../tests/ddl_pairs/setup.sql")


class Conn:
    def __init__(s, port, db='postgres', host='127.0.0.1'):
        s.k = socket.create_connection((host, port)); s.buf = b''; s.busy = False
        s.k.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        p = b'user\0postgres\0database\0' + db.encode() + b'\0\0'
        s.k.sendall(struct.pack('!II', len(p) + 8, 196608) + p); s.busy = True; s.out = []
        r = s.wait(20)
        assert r is not None and not any(x.startswith('ERR') for x in r), r
    def send(s, sql):
        assert not s.busy
        b = sql.encode() + b'\0'; s.k.sendall(b'Q' + struct.pack('!I', len(b) + 4) + b); s.busy = True; s.out = []
    def wait(s, t=10):
        end = time.time() + t
        while s.busy:
            while len(s.buf) >= 5:
                n = struct.unpack('!I', s.buf[1:5])[0]
                if len(s.buf) < n + 1: break
                c, d, s.buf = s.buf[:1], s.buf[5:n + 1], s.buf[n + 1:]
                if c == b'D':
                    m = struct.unpack('!H', d[:2])[0]; o = 2; row = []
                    for _ in range(m):
                        l = struct.unpack('!i', d[o:o + 4])[0]; o += 4
                        if l < 0: row.append('NULL')
                        else: row.append(d[o:o + l].decode()); o += l
                    s.out.append('|'.join(row))
                elif c == b'E':
                    f = {x[:1]: x[1:].decode() for x in d.split(b'\0') if x}
                    s.out.append('ERR %s %s' % (f[b'C'], f[b'M']))
                elif c == b'Z': s.busy = False; break
            if not s.busy: return s.out
            left = end - time.time()
            if left <= 0: return None
            if select.select([s.k], [], [], left)[0]:
                b = s.k.recv(65536)
                if not b: s.busy = False; s.out.append('ERR closed'); return s.out
                s.buf += b
        return s.out
    def q(s, sql, t=10):
        s.send(sql); r = s.wait(t); return r
    def close(s):
        s.k.close()


# The statements of a group run against each other, each also against itself.
G={}
G['table']=[
"CREATE INDEX n1 ON t(a)","CREATE INDEX n2 ON t(b)","CREATE TRIGGER g1 AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION tf()","CREATE TRIGGER g2 AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION tf()",
"ALTER TABLE k ADD FOREIGN KEY (x) REFERENCES t","ALTER TABLE k2 ADD FOREIGN KEY (x) REFERENCES t","ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES t","ALTER TABLE t ADD c1 int","ALTER TABLE t DROP b CASCADE","ALTER TABLE t ALTER b SET DEFAULT 'y'","ALTER TABLE t SET (fillfactor=50)",
"ALTER TABLE t ALTER a SET STATISTICS 10","ALTER TABLE t ALTER b SET STATISTICS 11","ALTER TABLE t ALTER a SET (n_distinct=5)","ALTER TABLE t OWNER TO ro1","ALTER TABLE t RENAME TO tt","ALTER TABLE t RENAME a TO aa","ALTER TABLE t SET SCHEMA s1",
"GRANT SELECT ON t TO ro1","GRANT INSERT ON t TO ro2","GRANT SELECT(a) ON t TO ro1","GRANT SELECT(b) ON t TO ro1","COMMENT ON TABLE t IS 'c'","COMMENT ON COLUMN t.a IS 'c'","ANALYZE t","CREATE STATISTICS ns ON a, b FROM t","ALTER STATISTICS st SET STATISTICS 7","DROP STATISTICS st",
"CREATE RULE r2 AS ON UPDATE TO t DO ALSO NOTHING","DROP RULE ru ON t","CREATE POLICY p2 ON t USING (false)","ALTER POLICY po ON t USING (false)","DROP POLICY po ON t","ALTER TABLE t ENABLE ROW LEVEL SECURITY","CREATE TABLE tc1() INHERITS (t)","CREATE TABLE tc2() INHERITS (t)",
"ALTER TABLE t VALIDATE CONSTRAINT ck","ALTER TABLE t ADD CHECK (a < 99) NOT VALID","ALTER TABLE t DROP CONSTRAINT ck","ALTER TABLE t ALTER a SET NOT NULL","DROP TABLE t CASCADE","TRUNCATE t","CLUSTER t USING i1","ALTER TABLE t CLUSTER ON i1","REINDEX TABLE t","REINDEX INDEX i1","ALTER INDEX i1 RENAME TO i9","ALTER INDEX i1 SET (fillfactor=60)","DROP INDEX i1",
"ALTER TABLE t DISABLE TRIGGER tg","ALTER TRIGGER tg ON t RENAME TO tz","DROP TRIGGER tg ON t","ALTER TABLE t REPLICA IDENTITY FULL","ALTER TABLE t SET UNLOGGED","ALTER TABLE t ALTER a TYPE bigint","CREATE VIEW nv AS SELECT a FROM t","CREATE OR REPLACE VIEW v AS SELECT a, b, id FROM t","CREATE TABLE lk (LIKE t INCLUDING ALL)","ALTER PUBLICATION pb ADD TABLE t","REFRESH MATERIALIZED VIEW mv","INSERT INTO t VALUES (99, 9, 'z')","SELECT count(*) FROM t","ALTER TABLE k ADD CONSTRAINT kk CHECK (x > 0)"]
G['part']=["ALTER TABLE p ATTACH PARTITION ct FOR VALUES FROM (20) TO (30)","ALTER TABLE p ATTACH PARTITION ct2 FOR VALUES FROM (30) TO (40)","CREATE TABLE p3 PARTITION OF p FOR VALUES FROM (40) TO (50)","CREATE TABLE p4 PARTITION OF p DEFAULT","ALTER TABLE p DETACH PARTITION p1","CREATE INDEX n1 ON p(a)","CREATE INDEX n2 ON p1(a)","CREATE INDEX n3 ON ONLY p(b)","ALTER TABLE p ADD c int","DROP TABLE p1","DROP TABLE p2","ANALYZE p","ANALYZE p1","CREATE TRIGGER g1 AFTER INSERT ON p FOR EACH ROW EXECUTE FUNCTION tf()","CREATE TRIGGER g2 AFTER INSERT ON p1 FOR EACH ROW EXECUTE FUNCTION tf()","ALTER TABLE p ADD FOREIGN KEY (a) REFERENCES t","ALTER TABLE ct ADD c int","GRANT SELECT ON p TO ro1","GRANT SELECT ON p1 TO ro1","COMMENT ON TABLE p IS 'c'","INSERT INTO p VALUES (1,1)","TRUNCATE p","ALTER TABLE p OWNER TO ro1","ALTER TABLE p1 RENAME TO p9","CREATE TABLE ihe() INHERITS (ih)","ALTER TABLE ihd INHERIT ih","ALTER TABLE ihc NO INHERIT ih","ALTER TABLE ih ADD w int","DROP TABLE ihc"]
G['seq']=["ALTER SEQUENCE q INCREMENT 2","ALTER SEQUENCE q CACHE 5","ALTER SEQUENCE q RESTART 50","ALTER SEQUENCE q OWNED BY k.x","ALTER SEQUENCE q RENAME TO qq","ALTER SEQUENCE q SET SCHEMA s1","ALTER SEQUENCE q OWNER TO ro1","GRANT USAGE ON SEQUENCE q TO ro1","GRANT SELECT ON SEQUENCE q TO ro2","ALTER SEQUENCE q SET UNLOGGED","COMMENT ON SEQUENCE q IS 'c'","DROP SEQUENCE q","SELECT nextval('q')","SELECT setval('q', 9)","ALTER TABLE k ALTER y SET DEFAULT nextval('q')","REASSIGN OWNED BY ro2 TO ro1","ALTER TABLE idt ALTER id RESTART 5","ALTER TABLE idt ALTER id SET INCREMENT 3","ALTER TABLE idt ALTER id DROP IDENTITY","TRUNCATE idt RESTART IDENTITY","INSERT INTO idt(x) VALUES (1)","ALTER TABLE idt SET SCHEMA s1","ALTER TABLE idt OWNER TO ro1","ALTER SEQUENCE idt_id_seq INCREMENT 7","ALTER SEQUENCE idt_id_seq RENAME TO zz"]
G['func']=["CREATE OR REPLACE FUNCTION f(i int) RETURNS int LANGUAGE sql AS 'SELECT i+1'","CREATE OR REPLACE FUNCTION f(i int) RETURNS int LANGUAGE sql AS 'SELECT i+2'","ALTER FUNCTION f COST 5","ALTER FUNCTION f SET work_mem='1MB'","ALTER FUNCTION f OWNER TO ro1","ALTER FUNCTION f RENAME TO ff","ALTER FUNCTION f SET SCHEMA s1","GRANT EXECUTE ON FUNCTION f TO ro1","GRANT EXECUTE ON FUNCTION f TO ro2","COMMENT ON FUNCTION f IS 'c'","COMMENT ON FUNCTION f IS 'd'","DROP FUNCTION f","CREATE VIEW fv AS SELECT f(1)","SELECT f(1)","ALTER TABLE k ALTER x SET DEFAULT f(1)","CREATE FUNCTION f(i text) RETURNS int LANGUAGE sql AS 'SELECT 1'","CREATE FUNCTION g1() RETURNS int LANGUAGE sql AS 'SELECT 1'","CREATE FUNCTION g2() RETURNS int LANGUAGE sql AS 'SELECT 1'","CREATE OR REPLACE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'","CREATE TRIGGER g1 AFTER INSERT ON k FOR EACH ROW EXECUTE FUNCTION tf()","DROP FUNCTION tf() CASCADE","ALTER AGGREGATE ag(int) RENAME TO ag2","ALTER AGGREGATE ag(int) OWNER TO ro1","DROP AGGREGATE ag(int)"]
G['type']=["ALTER TYPE e ADD VALUE 'c'","ALTER TYPE e ADD VALUE 'd' BEFORE 'a'","ALTER TYPE e RENAME VALUE 'a' TO 'z'","ALTER TYPE e RENAME TO ee","ALTER TYPE e OWNER TO ro1","ALTER TYPE e SET SCHEMA s1","GRANT USAGE ON TYPE e TO ro1","GRANT USAGE ON TYPE e TO ro2","COMMENT ON TYPE e IS 'c'","DROP TYPE e CASCADE","CREATE TABLE et(x e)","ALTER TYPE co ADD ATTRIBUTE z int","ALTER TYPE co RENAME ATTRIBUTE x TO xx","ALTER TYPE co RENAME TO cc","ALTER TYPE co OWNER TO ro1","DROP TYPE co","CREATE TABLE cot(x co)","ALTER DOMAIN d ADD CONSTRAINT d2 CHECK (VALUE < 100)","ALTER DOMAIN d ADD CONSTRAINT d3 CHECK (VALUE < 200)","ALTER DOMAIN d DROP CONSTRAINT dc","ALTER DOMAIN d SET DEFAULT 5","ALTER DOMAIN d SET NOT NULL","ALTER DOMAIN d RENAME TO dd","ALTER DOMAIN d OWNER TO ro1","COMMENT ON DOMAIN d IS 'c'","DROP DOMAIN d","CREATE TABLE dt(x d)"]
G['schema']=["GRANT USAGE ON SCHEMA s1 TO ro1","GRANT CREATE ON SCHEMA s1 TO ro2","ALTER SCHEMA s1 OWNER TO ro1","ALTER SCHEMA s1 RENAME TO s9","COMMENT ON SCHEMA s1 IS 'c'","COMMENT ON SCHEMA s1 IS 'd'","DROP SCHEMA s1","CREATE TABLE s1.a1(x int)","CREATE TABLE s1.a2(x int)","CREATE TABLE s1.a1(y int)","CREATE TABLE IF NOT EXISTS s1.a1(y int)","ALTER TABLE k SET SCHEMA s1","CREATE SCHEMA s3","CREATE SCHEMA s4","ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO ro1","ALTER DEFAULT PRIVILEGES GRANT INSERT ON TABLES TO ro2","ALTER DEFAULT PRIVILEGES GRANT USAGE ON SEQUENCES TO ro1","ALTER DEFAULT PRIVILEGES IN SCHEMA s1 GRANT SELECT ON TABLES TO ro1","ALTER DEFAULT PRIVILEGES IN SCHEMA s2 GRANT SELECT ON TABLES TO ro1","DROP OWNED BY ro2","GRANT SELECT ON ALL TABLES IN SCHEMA public TO ro2"]
G['view']=["CREATE OR REPLACE VIEW v AS SELECT a, b, 1 AS c FROM t","CREATE OR REPLACE VIEW v AS SELECT a, b, 2 AS d FROM t","ALTER VIEW v RENAME TO vv","ALTER VIEW v OWNER TO ro1","ALTER VIEW v SET SCHEMA s1","ALTER VIEW v SET (security_barrier=true)","ALTER VIEW v ALTER a SET DEFAULT 3","ALTER VIEW v RENAME a TO aa","GRANT SELECT ON v TO ro1","GRANT INSERT ON v TO ro2","COMMENT ON VIEW v IS 'c'","DROP VIEW v","CREATE VIEW v2 AS SELECT a FROM v","SELECT count(*) FROM v","REFRESH MATERIALIZED VIEW mv","REFRESH MATERIALIZED VIEW CONCURRENTLY mv","ALTER MATERIALIZED VIEW mv RENAME TO mw","ALTER MATERIALIZED VIEW mv OWNER TO ro1","CREATE INDEX n1 ON mv(a)","COMMENT ON MATERIALIZED VIEW mv IS 'c'","GRANT SELECT ON mv TO ro1","DROP MATERIALIZED VIEW mv","ANALYZE mv"]
G['misc']=["ALTER PUBLICATION pb ADD TABLE k2","ALTER PUBLICATION pb ADD TABLE t","ALTER PUBLICATION pb SET (publish='insert')","ALTER PUBLICATION pb RENAME TO pc","ALTER PUBLICATION pb OWNER TO postgres","COMMENT ON PUBLICATION pb IS 'c'","DROP PUBLICATION pb","CREATE PUBLICATION pd FOR ALL TABLES","ALTER STATISTICS st RENAME TO su","ALTER STATISTICS st OWNER TO ro1","COMMENT ON STATISTICS st IS 'c'","ANALYZE t",
"ALTER SERVER sv OPTIONS (ADD x '1')","ALTER SERVER sv OPTIONS (ADD y '1')","ALTER SERVER sv OWNER TO postgres","ALTER USER MAPPING FOR postgres SERVER sv OPTIONS (ADD x '1')","CREATE USER MAPPING FOR ro1 SERVER sv","GRANT USAGE ON FOREIGN SERVER sv TO ro1","DROP SERVER sv CASCADE","CREATE FOREIGN TABLE ft(x int) SERVER sv","ALTER FOREIGN DATA WRAPPER fw OPTIONS (ADD x '1')","GRANT USAGE ON FOREIGN DATA WRAPPER fw TO ro1",
"ALTER TEXT SEARCH CONFIGURATION tc ALTER MAPPING FOR word WITH english_stem","ALTER TEXT SEARCH CONFIGURATION tc RENAME TO td","DROP TEXT SEARCH CONFIGURATION tc","ALTER COLLATION cl RENAME TO cm","DROP COLLATION cl","ALTER OPERATOR === (int,int) OWNER TO ro1","DROP OPERATOR === (int,int)","DROP CAST (int AS e)","GRANT USAGE ON LANGUAGE plpgsql TO ro1","COMMENT ON LANGUAGE plpgsql IS 'c'","COMMENT ON EXTENSION plpgsql IS 'c'","SELECT lo_create(4242)","SELECT lo_create(4243)","GRANT SET ON PARAMETER work_mem TO ro1","SECURITY LABEL ON TABLE t IS NULL"]
G['cluster']=["ALTER ROLE ro1 SET work_mem='1MB'","ALTER ROLE ro1 SET search_path='x'","ALTER ROLE ro2 SET work_mem='1MB'","ALTER ROLE ro1 CONNECTION LIMIT 5","ALTER ROLE ro1 CREATEDB","ALTER ROLE ro2 CREATEDB","ALTER ROLE ro1 RENAME TO ro9","GRANT ro1 TO ro2","GRANT ro1 TO ro3","GRANT ro1 TO ro2 WITH ADMIN OPTION","REVOKE ro3 FROM ro2","COMMENT ON ROLE ro1 IS 'c'","DROP ROLE ro1","CREATE ROLE ro4","CREATE ROLE ro5","ALTER DATABASE @ SET work_mem='1MB'","ALTER DATABASE @ SET search_path='x'","ALTER DATABASE @ CONNECTION LIMIT 9","ALTER DATABASE @ OWNER TO ro2","GRANT CONNECT ON DATABASE @ TO ro2","GRANT CREATE ON DATABASE @ TO ro3","COMMENT ON DATABASE @ IS 'c'","ALTER ROLE ro1 IN DATABASE @ SET work_mem='1MB'","GRANT SET ON PARAMETER work_mem TO ro2","GRANT SET ON PARAMETER work_mem TO ro3","GRANT SET ON PARAMETER maintenance_work_mem TO ro2","CREATE TABLE cl1(x int)","GRANT SELECT ON k TO ro1","ALTER TABLE k OWNER TO ro1","SELECT 1"]
# One of each kind against one of every other kind: they mostly don't meet.
G['cross']=["CREATE INDEX n1 ON t(a)","ALTER TABLE k ADD z int","CREATE TABLE x1(i int)","CREATE TABLE x2(i int primary key)","ALTER TABLE p ATTACH PARTITION ct FOR VALUES FROM (20) TO (30)","ALTER SEQUENCE q INCREMENT 2","CREATE OR REPLACE FUNCTION f(i int) RETURNS int LANGUAGE sql AS 'SELECT i+1'","ALTER TYPE e ADD VALUE 'c'","ALTER DOMAIN d SET DEFAULT 5","GRANT USAGE ON SCHEMA s1 TO ro1","GRANT USAGE ON SCHEMA s2 TO ro1","ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO ro1","CREATE OR REPLACE VIEW v AS SELECT a, b, 1 AS c FROM t","COMMENT ON TABLE ihd IS 'c'","COMMENT ON FUNCTION tf IS 'c'","ALTER PUBLICATION pb ADD TABLE k2","ALTER SERVER sv OPTIONS (ADD x '1')","ANALYZE t","GRANT USAGE ON TYPE e TO ro1","DROP TABLE ihd","GRANT SELECT ON k TO ro1","GRANT EXECUTE ON FUNCTION tf TO ro1","SELECT lo_create(4242)","CREATE EXTENSION pg_trgm","ALTER ROLE ro1 SET work_mem='1MB'","REFRESH MATERIALIZED VIEW mv"]
STATE=["SELECT relname, relnamespace::regnamespace, relowner::regrole, relkind, relpersistence, relhasindex, relhasrules, relhastriggers, relhassubclass, relispartition, relchecks, relnatts, relrowsecurity, reloptions, relacl FROM pg_class WHERE oid>=16384 AND relnamespace<>'pg_toast'::regnamespace",
"SELECT attrelid::regclass::text, attname, atttypid::regtype, attnotnull, atthasdef, attstattarget, attoptions, attacl, attisdropped FROM pg_attribute WHERE attrelid>=16384 AND attnum>0 AND attrelid NOT IN (SELECT oid FROM pg_class WHERE relkind='t' OR relnamespace='pg_toast'::regnamespace)",
"SELECT conname, conrelid::regclass, contypid::regtype, contype, convalidated, pg_get_constraintdef(oid) FROM pg_constraint WHERE oid>=16384","SELECT proname, prosrc, procost, proconfig, proowner::regrole, proacl, pronamespace::regnamespace FROM pg_proc WHERE oid>=16384",
"SELECT typname, typowner::regrole, typacl, typdefault, typnotnull, typnamespace::regnamespace FROM pg_type WHERE oid>=16384 AND typtype IN ('e','d','c')","SELECT enumlabel, enumsortorder FROM pg_enum","SELECT nspname, nspowner::regrole, nspacl FROM pg_namespace WHERE oid>=16384",
"SELECT defaclrole::regrole, defaclnamespace::regnamespace, defaclobjtype, defaclacl FROM pg_default_acl","SELECT classoid::regclass, description FROM pg_description WHERE objoid>=16384","SELECT tgname, tgenabled, tgrelid::regclass FROM pg_trigger WHERE NOT tgisinternal","SELECT polname, pg_get_expr(polqual,polrelid) FROM pg_policy",
"SELECT seqrelid::regclass, seqincrement, seqcache FROM pg_sequence","SELECT pubname, puballtables, pubinsert, pubupdate, (SELECT array_agg(prrelid::regclass::text ORDER BY 1) FROM pg_publication_rel r WHERE prpubid=p.oid) FROM pg_publication p","SELECT srvname, srvoptions, srvacl FROM pg_foreign_server",
"SELECT inhrelid::regclass, inhparent::regclass FROM pg_inherits","SELECT stxname, stxstattarget, stxowner::regrole FROM pg_statistic_ext","SELECT definition FROM pg_views WHERE schemaname IN ('public','s1')",
"SELECT rolname, rolcreatedb, rolconnlimit FROM pg_roles WHERE rolname LIKE 'ro_%'","SELECT roleid::regrole::text, member::regrole::text, admin_option FROM pg_auth_members WHERE roleid>=16384","SELECT setrole::regrole, setconfig FROM pg_db_role_setting","SELECT parname, paracl FROM pg_parameter_acl"]


def run_shard(port, out, only, si, serial):
    out = '%s.%d' % (out, si)
    tag, db, tpl = '_%d' % si, 'ddlp%d' % si, 'ddlpt%d' % si
    def rn(q):  # (roles are the cluster's: each shard has its own)
        return re.sub(r"\bro(\d)\b", lambda m: "ro" + m.group(1) + tag, q).replace('@', db)
    def bad(r): return r is None or any(x.startswith('ERR') for x in r)
    def ok(r, what):
        if bad(r): raise SystemExit('%s: %s' % (what, r))
    def shown(r): return r.replace(tag, '').replace(db, '@')
    a = Conn(port); ctl = Conn(port)
    def clean():
        for _ in range(9):
            for g in range(1, 10):
                for q in ("DROP OWNED BY ro%d%s", "DROP ROLE IF EXISTS ro%d%s"): a.q(q % (g, tag), 30)
            if not a.q("SELECT 1 FROM pg_roles WHERE rolname ~ '^ro[0-9]%s$'" % tag): return
            time.sleep(.1)
    def roles():
        for g in (1, 2, 3): ok(a.q("CREATE ROLE ro%d%s" % (g, tag)), 'role')
        ok(a.q("GRANT ro3%s TO ro2%s" % (tag, tag)), 'grant')
    def drop(d): a.q("DROP DATABASE IF EXISTS %s WITH (FORCE)" % d, 30)
    drop(db); drop(tpl); clean(); roles(); ok(a.q("CREATE DATABASE " + tpl, 60), 'template')
    b = Conn(port, tpl)
    for l in open(SETUP):
        if l.strip() and not l.startswith('--'): ok(b.q(rn(l), 60), l)
    b.close(); n = 0
    with open(out, 'w') as f, open(out + '.st', 'w') as sf:
        for g, A, B in ((g, A, B) for g, L in G.items() if not only or g in only for A in L for B in L):
            n += 1
            # (Parameters' privileges have no owner to tell the shards' apart.)
            if (0 if 'PARAMETER' in A + B else n % SHARDS) != si: continue
            drop(db)
            if g == 'cluster' or 'ROLE' in A + B: clean(); roles()
            for _ in range(50):  # (55006: a connection to the template may still be closing)
                r = a.q("CREATE DATABASE %s TEMPLATE %s" % (db, tpl), 60)
                if not bad(r) or '55006' not in r[0]: break
                time.sleep(.05)
            ok(r, 'create'); s1, s2 = Conn(port, db), Conn(port, db); pid = s2.q("SELECT pg_backend_pid()")[0]
            ok(s1.q("BEGIN"), 'begin'); r = s1.q(rn(A), 20)
            if bad(r): res = 'A: ' + ' '.join(['stuck'] if r is None else r)
            else:
                if serial: s1.q("COMMIT", 20)
                s2.send(rn(B)); end = time.time() + 15; r = None; w = ''
                while time.time() < end:
                    r = s2.wait(.02)
                    if r is not None: break
                    if ctl.q("SELECT cardinality(pg_blocking_pids(%s))>0" % pid) == ['t']: w = 'waits, '; break
                if r is None and not w: w = 'stuck, '
                c = s1.q("COMMIT", 20)
                if r is None: r = s2.wait(20)
                first = lambda r: next((x for x in (['ERR never'] if r is None else r) if x.startswith('ERR')), None)
                res = w + (first(r) or 'ok')
                if first(c): res += '; A at commit: ' + first(c)
            print(g, A, B, shown(res), sep=' | ', file=f)
            print('==', g, '|', A, '|', B, file=sf)
            for q in STATE: print(shown('\n'.join(s2.q('SELECT * FROM (%s) x ORDER BY x::text COLLATE "C"' % q, 20) or ['none'])), file=sf)
            s1.close(); s2.close()
    drop(db); drop(tpl); clean()


def run(port, out, only, serial):
    me = [sys.executable, os.path.abspath(__file__), 'shard', str(port), out, str(int(serial))]
    ps = [subprocess.Popen(me + [str(i)] + only) for i in range(SHARDS)]
    if any([p.wait() for p in ps]): sys.exit('a shard failed')
    parts = ['%s.%d' % (out, i) for i in range(SHARDS)]
    with open(out, 'w') as f: f.writelines(sorted(l for p in parts for l in open(p)))
    with open(out + '.st', 'w') as f:
        for p in parts: f.write(open(p + '.st').read())
    for p in parts: os.remove(p); os.remove(p + '.st')


def outcomes(p):
    return {tuple(l.rstrip('\n').split(' | ')[:3]): ' | '.join(l.rstrip('\n').split(' | ')[3:]) for l in open(p)}


def diff(ref, out):
    a, b = outcomes(ref), outcomes(out)
    def kind(r):
        first, _, commit = r.partition('; A at commit: ERR ')
        what = 'ERR ' + first.split('ERR ')[1][:5] if 'ERR ' in first else 'stuck' if 'stuck' in first else 'ok'
        return ('A: ' if r.startswith('A:') else 'waits, ' if r.startswith('waits') else '') + what + (', A fails at commit ' + commit[:5] if commit else '')
    c = collections.defaultdict(list)
    for k in b:
        if k in a and a[k] != b[k]: c[k[0], kind(a[k]), kind(b[k])].append(k)
    print('%d of %d the same' % (sum(a.get(k) == b[k] for k in b), len(b)))
    for (g, x, y), ks in sorted(c.items(), key=lambda i: -len(i[1])): print('%4d %s | %s | here: %s | e.g. %s // %s' % (len(ks), g, x, y, ks[0][1], ks[0][2]))


def lost(out, serial):
    # (Not the other shards' roles, their settings and parameters, nor temporary schemas' numbers.)
    skip = re.compile(r'\bro\d_\d|^-\|\{|^\d+\|\{|^(maintenance_)?work_mem\||^pg_(toast_)?temp')
    def states(p):
        d = {}
        for x in ('\n' + open(p + '.st').read()).split('\n== ')[1:]:
            h, _, t = x.partition('\n'); d[tuple(h.split(' | '))] = [l for l in t.split('\n') if not skip.search(l)]
        return d
    r, rs, ss = outcomes(out), states(out), states(serial); n = m = 0
    for k, v in sorted(r.items()):
        if 'ERR' in v or k not in ss: continue
        n += 1; ab, ba = ss[k], ss[k[0], k[2], k[1]]
        if rs[k] in (ab, ba): continue
        m += 1; A, R = set(ab), set(rs[k])
        print(' | '.join(k), '\n   missing:', ' ## '.join(sorted(A - R))[:400], '\n   extra:  ', ' ## '.join(sorted(R - A))[:400])
    print('%d of %d pairs that succeed end in neither serial state' % (m, n))


a = sys.argv[1:]
if a[:1] == ['shard']: run_shard(int(a[1]), a[2], a[5:], int(a[4]), a[3] == '1')
elif a[:2] == ['run', '--serial'] and len(a) > 3: run(int(a[2]), a[3], a[4:], True)
elif a[:1] == ['run'] and len(a) > 2: run(int(a[1]), a[2], a[3:], False)
elif a[:1] == ['diff'] and len(a) == 3: diff(*a[1:])
elif a[:1] == ['lost'] and len(a) == 3: lost(*a[1:])
else: sys.exit(__doc__)
