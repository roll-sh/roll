-- Writes into parts of one column's parts: each value, and each subscript, is computed once, in the order written.
CREATE TYPE a365po_pt AS (x int, y int); CREATE TYPE a365po_nt AS (p a365po_pt, q a365po_pt, z int); CREATE TYPE a365po_dt AS (n a365po_nt, w int); CREATE SEQUENCE a365po_sq; CREATE TABLE a365po_log(n serial, v text);
CREATE FUNCTION a365po_f(t text) RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO a365po_log(v) VALUES (t); RETURN nextval('a365po_sq'); END $$; CREATE VIEW a365po_ran AS SELECT string_agg(v, ',' ORDER BY n) FROM a365po_log;
CREATE TABLE a365po_t (id int, n a365po_nt, a int[], ap a365po_pt[], d a365po_dt, j jsonb);
-- Two fields of a field.
INSERT INTO a365po_t (id, n.p.x, n.p.y) VALUES (1, a365po_f('x'), a365po_f('y')); SELECT * FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- Three deep.
INSERT INTO a365po_t (id, d.n.p.x, d.n.p.y, d.n.q.x, d.w) VALUES (1, a365po_f('x'), a365po_f('y'), a365po_f('qx'), a365po_f('w')); SELECT * FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- Fields of different fields.
INSERT INTO a365po_t (id, n.p.x, n.q.y, n.z) VALUES (1, a365po_f('x'), a365po_f('qy'), a365po_f('z')); SELECT * FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- A field of an element.
INSERT INTO a365po_t (id, ap[1].x, ap[1].y) VALUES (1, a365po_f('x'), a365po_f('y')); SELECT * FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- Elements.
INSERT INTO a365po_t (id, a[1], a[2], a[3]) VALUES (1, a365po_f('1'), a365po_f('2'), a365po_f('3')); SELECT * FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- UPDATE.
INSERT INTO a365po_t (id, n, d, ap) VALUES (1, ROW(ROW(10,11),ROW(12,13),14), ROW(ROW(ROW(1,2),ROW(3,4),5),6), ARRAY[ROW(7,8)::a365po_pt]);
UPDATE a365po_t SET n.p.x = a365po_f('x'), n.p.y = a365po_f('y'); SELECT n FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_log; UPDATE a365po_t SET d.n.p.x = a365po_f('x'), d.n.p.y = a365po_f('y'), d.n.z = a365po_f('z'); SELECT d FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_log; UPDATE a365po_t SET ap[1].x = a365po_f('x'), ap[1].y = a365po_f('y'); SELECT ap FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- A subscript that is called.
UPDATE a365po_t SET a[a365po_f('t')] = 5, ap[a365po_f('s')].x = 1; SELECT ap, a FROM a365po_t; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- Several rows, INSERT SELECT, ON CONFLICT, MERGE.
INSERT INTO a365po_t (id, n.p.x, n.p.y) VALUES (1, a365po_f('a'), a365po_f('b')), (2, a365po_f('c'), a365po_f('d')); SELECT id, n FROM a365po_t ORDER BY id; SELECT * FROM a365po_ran; TRUNCATE a365po_t, a365po_log; ALTER SEQUENCE a365po_sq RESTART;
INSERT INTO a365po_t (id, n.p.x, n.p.y) SELECT g, a365po_f('a'), a365po_f('b') FROM generate_series(1,2) g; SELECT id, n FROM a365po_t ORDER BY id; SELECT * FROM a365po_ran; TRUNCATE a365po_log; ALTER SEQUENCE a365po_sq RESTART;
CREATE UNIQUE INDEX ON a365po_t (id); INSERT INTO a365po_t VALUES (1) ON CONFLICT (id) DO UPDATE SET n.p.x = a365po_f('x'), n.p.y = a365po_f('y'); SELECT id, n FROM a365po_t ORDER BY id; SELECT * FROM a365po_ran; TRUNCATE a365po_log; ALTER SEQUENCE a365po_sq RESTART;
MERGE INTO a365po_t USING (VALUES (1),(9)) s(i) ON a365po_t.id = s.i WHEN MATCHED THEN UPDATE SET n.p.x = a365po_f('ux'), n.p.y = a365po_f('uy') WHEN NOT MATCHED THEN INSERT (id, n.p.x, n.p.y) VALUES (s.i, a365po_f('ix'), a365po_f('iy')); SELECT id, n FROM a365po_t ORDER BY id; SELECT * FROM a365po_ran; TRUNCATE a365po_log; ALTER SEQUENCE a365po_sq RESTART;
-- Random(), and jsonb.
INSERT INTO a365po_t (id, n.p.x, n.p.y) VALUES (20, 1, (SELECT a365po_f('sub'))); SELECT id, n FROM a365po_t WHERE id = 20; SELECT * FROM a365po_ran; TRUNCATE a365po_log; ALTER SEQUENCE a365po_sq RESTART;
UPDATE a365po_t SET j['a'] = to_jsonb(a365po_f('ja')), j['b'] = to_jsonb(a365po_f('jb')), j['c']['d'] = to_jsonb(a365po_f('jd')) WHERE id = 20; SELECT j FROM a365po_t WHERE id = 20; SELECT * FROM a365po_ran;
-- In a rule's action, and as EXPLAIN shows it.
CREATE TABLE a365po_u (id int, n a365po_nt); CREATE TABLE a365po_v (id int); CREATE RULE r AS ON INSERT TO a365po_v DO ALSO INSERT INTO a365po_u (id, n.p.x, n.p.y) VALUES (new.id, a365po_f('rx'), a365po_f('ry'));
INSERT INTO a365po_v VALUES (1); SELECT * FROM a365po_u; SELECT * FROM a365po_ran; TRUNCATE a365po_log;
SELECT pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename = 'r' AND ev_class = 'a365po_v'::regclass;
EXPLAIN (VERBOSE, COSTS OFF) UPDATE a365po_u SET n.p.x = 1, n.p.y = id, n.z = 3;
-- A part of nothing, and a subscript that is NULL: refused before the value is computed.
UPDATE a365po_u SET n = NULL; UPDATE a365po_u SET n.p.y = 5; SELECT n, n IS NULL, (n).p IS NULL FROM a365po_u;
CREATE TABLE a365po_w (a int[], j jsonb); INSERT INTO a365po_w VALUES (NULL, NULL); UPDATE a365po_w SET a[NULL::int] = a365po_f('never'); UPDATE a365po_w SET j[NULL::text] = to_jsonb(a365po_f('never')); SELECT * FROM a365po_ran;
DROP TABLE a365po_w, a365po_v, a365po_u, a365po_t; DROP VIEW a365po_ran; DROP FUNCTION a365po_f; DROP TABLE a365po_log; DROP SEQUENCE a365po_sq; DROP TYPE a365po_dt, a365po_nt, a365po_pt;
