-- A sub-select run ahead of the rows is a value like any other to an index condition under row security; one that reads the row is not. By kind of policy.
CREATE SCHEMA a365pp; SET search_path = a365pp; SET app.uid = '5'; CREATE ROLE a365pp_u; GRANT USAGE ON SCHEMA a365pp TO a365pp_u;
CREATE FUNCTION uid() RETURNS int LANGUAGE sql STABLE AS $$ SELECT current_setting('app.uid')::int $$;
CREATE FUNCTION tells(int) RETURNS int LANGUAGE plpgsql STABLE AS $$ BEGIN RAISE NOTICE 'told %', $1; RETURN $1; END $$;
CREATE TABLE doc (id int PRIMARY KEY, owner int, org int, body text); INSERT INTO doc SELECT i, i % 1000, i % 50, 'b' || i FROM generate_series(1, 20000) i; CREATE INDEX doc_owner ON doc (owner); CREATE INDEX doc_org ON doc (org, id);
CREATE TABLE cur (k int); INSERT INTO cur VALUES (7005); ANALYZE doc, cur; GRANT ALL ON doc, cur TO a365pp_u; ALTER TABLE doc ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON doc USING (org < 40);
CREATE FUNCTION plans(what text, but text = '-') RETURNS SETOF text LANGUAGE plpgsql AS $$ DECLARE q text; l text; BEGIN
  FOREACH q IN ARRAY ARRAY['SELECT * FROM doc', 'SELECT * FROM doc WHERE id = 7005', 'SELECT id FROM doc WHERE org = 5 AND id > 19000', 'SELECT * FROM doc WHERE id = (SELECT max(k) FROM cur)', 'SELECT * FROM doc WHERE owner = (SELECT uid())', 'SELECT * FROM doc WHERE owner = (SELECT current_setting(''app.uid'')::int)',
    'SELECT * FROM doc WHERE id = ANY (ARRAY(SELECT k FROM cur))', 'SELECT * FROM doc WHERE id > (SELECT max(k) + 12900 FROM cur)', 'SELECT * FROM doc WHERE org = 5 AND id = (SELECT max(k) FROM cur)', 'SELECT * FROM doc WHERE id = (SELECT max(id) FROM doc WHERE org = 3)',
    'SELECT * FROM doc WHERE id = (SELECT tells(k) FROM cur)', 'SELECT * FROM doc WHERE id = (SELECT k FROM cur WHERE k = org)', 'SELECT * FROM doc WHERE (id, owner) = (SELECT k, 5 FROM cur)', 'SELECT c.k, (SELECT body FROM doc WHERE id = c.k) FROM cur c', 'SELECT c.k, (SELECT body FROM doc WHERE id = (SELECT c.k)) FROM cur c',
    'UPDATE doc SET body = ''x'' WHERE id = (SELECT max(k) FROM cur)', 'DELETE FROM doc WHERE id = (SELECT max(k) FROM cur)', 'SELECT * FROM doc WHERE id = (SELECT max(k) FROM cur) FOR UPDATE', 'DELETE FROM doc WHERE ctid = (SELECT ''(0,1)''::tid)'] LOOP
    CONTINUE WHEN q LIKE but; RETURN NEXT '== ' || what || ': ' || q; FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP RETURN NEXT l; END LOOP; END LOOP; END $$;
SET ROLE a365pp_u;
SELECT * FROM plans('a comparison');
SELECT * FROM doc WHERE id = (SELECT max(k) FROM cur); SELECT * FROM doc WHERE id = (SELECT tells(k) FROM cur); SELECT id FROM doc WHERE id = (SELECT max(k) + 45 FROM cur); SELECT id FROM doc WHERE id = (SELECT tells(k + 45) FROM cur); SELECT id FROM doc WHERE owner = (SELECT uid()) AND id < 3000 ORDER BY 1;
RESET ROLE; ALTER POLICY p ON doc USING (owner = (SELECT uid())); SET ROLE a365pp_u;
SELECT * FROM plans('its own sub-select', '%(SELECT%');
RESET ROLE; CREATE POLICY r ON doc AS RESTRICTIVE USING (org < 40); SET ROLE a365pp_u;
SELECT * FROM plans('behind a restrictive one', '%(SELECT%'); SELECT id, owner FROM doc WHERE id < 4000 ORDER BY 1;
RESET ROLE; DROP POLICY r ON doc; ALTER POLICY p ON doc USING (tells(org) < 0); SET ROLE a365pp_u;
SELECT * FROM plans('a function of the row');
RESET ROLE; ALTER POLICY p ON doc USING (owner IN (SELECT k FROM cur) OR org = 5); SET ROLE a365pp_u;
SELECT * FROM plans('a list', '%(SELECT%');
RESET ROLE; ALTER POLICY p ON doc USING (org < 40); CREATE VIEW bv WITH (security_barrier, security_invoker) AS SELECT * FROM doc WHERE owner > 0; GRANT ALL ON bv TO a365pp_u; SET ROLE a365pp_u;
EXPLAIN (COSTS OFF) SELECT * FROM bv WHERE id = (SELECT max(k) FROM cur); EXPLAIN (COSTS OFF) UPDATE bv SET body = 'y' WHERE id = (SELECT max(k) FROM cur); EXPLAIN (COSTS OFF) DELETE FROM bv WHERE owner = (SELECT uid());
RESET ROLE; ALTER TABLE doc DISABLE ROW LEVEL SECURITY; ALTER VIEW bv RESET (security_invoker); SET ROLE a365pp_u;
EXPLAIN (COSTS OFF) SELECT * FROM doc WHERE id = (SELECT max(k) FROM cur); EXPLAIN (COSTS OFF) SELECT * FROM bv WHERE id = (SELECT max(k) FROM cur); EXPLAIN (COSTS OFF) UPDATE bv SET body = 'y' WHERE id = (SELECT max(k) FROM cur); RESET ROLE;
-- a partition whose columns stand elsewhere, under a policy that isn't leakproof
CREATE TABLE pt (id int, n numeric, t text, g int) PARTITION BY LIST (g); CREATE TABLE pt1 PARTITION OF pt FOR VALUES IN (1); CREATE TABLE pt2 (t text, g int, id int, n numeric); ALTER TABLE pt ATTACH PARTITION pt2 FOR VALUES IN (2);
INSERT INTO pt SELECT i, i % 500, 't' || i % 300, 1 + i % 2 FROM generate_series(1, 6000) i; CREATE INDEX ON pt (n); CREATE INDEX ON pt (id); ANALYZE pt; GRANT ALL ON pt TO a365pp_u; ALTER TABLE pt ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON pt USING (n = 5); SET ROLE a365pp_u;
EXPLAIN (COSTS OFF) SELECT * FROM pt; EXPLAIN (COSTS OFF) SELECT * FROM pt WHERE t > 't2'; EXPLAIN (COSTS OFF) UPDATE pt SET t = 'x' WHERE t > 't2'; SELECT count(*), sum(id) FROM pt;
RESET ROLE; CREATE POLICY r ON pt AS RESTRICTIVE USING (n < 7 AND t <> 't3'); SET ROLE a365pp_u; EXPLAIN (COSTS OFF) SELECT * FROM pt; EXPLAIN (COSTS OFF) SELECT * FROM pt WHERE id = 505; RESET ROLE;
-- UPDATE's policies, then SELECT's
CREATE FUNCTION say(t text, i int) RETURNS bool LANGUAGE plpgsql COST 1 AS $$ BEGIN RAISE NOTICE '% %', t, i; RETURN i < 3; END $$;
CREATE TABLE f (id int); INSERT INTO f VALUES (1), (2), (3); GRANT ALL ON f TO a365pp_u; ALTER TABLE f ENABLE ROW LEVEL SECURITY; CREATE POLICY s ON f FOR SELECT USING (say('select', id)); CREATE POLICY u ON f FOR UPDATE USING (say('update', id)); CREATE POLICY rs ON f AS RESTRICTIVE FOR SELECT USING (say('select restrictive', id)); CREATE POLICY ru ON f AS RESTRICTIVE FOR UPDATE USING (say('update restrictive', id));
SET ROLE a365pp_u; SELECT * FROM f; SELECT * FROM f FOR UPDATE; SELECT * FROM f FOR KEY SHARE; EXPLAIN (COSTS OFF) SELECT * FROM f FOR SHARE; EXPLAIN (COSTS OFF) SELECT * FROM f a JOIN f b USING (id) FOR UPDATE OF b; RESET ROLE;
-- statistics on several columns, for who may read just those
CREATE TABLE x (a int, b int, c numeric, d numeric, e int); INSERT INTO x SELECT i % 10, i % 10, i % 8, i % 8, i FROM generate_series(1, 4000) i; CREATE STATISTICS xs (mcv) ON a, b FROM x; CREATE STATISTICS xn (mcv) ON c, d FROM x; ANALYZE x; GRANT SELECT (a, b, c, d) ON x TO a365pp_u;
CREATE FUNCTION rows_of(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE j json; BEGIN EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j; RETURN j->0->'Plan'->>'Plan Rows'; END $$;
SET ROLE a365pp_u; SELECT rows_of('SELECT a FROM x WHERE a = 1 AND b = 1'), rows_of('SELECT a FROM x WHERE c = 1 AND d = 1'), rows_of('SELECT a FROM x WHERE c = 1 OR d = 1'), rows_of('SELECT a FROM x WHERE c IN (1, 2) AND d IN (1, 2)');
RESET ROLE; REVOKE SELECT (d) ON x FROM a365pp_u; ALTER TABLE x ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON x USING (a >= 0); GRANT SELECT (d) ON x TO a365pp_u; SET ROLE a365pp_u; SELECT rows_of('SELECT a FROM x WHERE a = 1 AND b = 1'), rows_of('SELECT a FROM x WHERE c = 1 AND d = 1'); RESET ROLE;
DROP SCHEMA a365pp CASCADE; DROP OWNED BY a365pp_u; DROP ROLE a365pp_u;
