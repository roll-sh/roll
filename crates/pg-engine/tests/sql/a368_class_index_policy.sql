-- The index found by a class's late clause, under a policy `g = id`: what else the policy says stays before the caller's conditions,
-- which of two indexes is taken, a policy that is NULL, and kept plans under another role.
DROP ROLE IF EXISTS cp_u;
DROP ROLE IF EXISTS cp_w;
CREATE ROLE cp_u;
CREATE ROLE cp_w;
CREATE FUNCTION cp_tell(int) RETURNS bool LANGUAGE plpgsql STABLE COST 1 AS 'BEGIN IF $1 = 3 THEN RAISE EXCEPTION ''saw a hidden row''; END IF; RETURN true; END';
CREATE TABLE cp_t (id int PRIMARY KEY, g int, own text, v int, w int);
INSERT INTO cp_t SELECT i, i, CASE WHEN i % 7 = 3 THEN 'other' ELSE 'me' END, i % 7, i % 1000 FROM generate_series(1, 5000) i;
CREATE INDEX cp_t_v ON cp_t (v);
CREATE INDEX cp_t_w ON cp_t (w);
ALTER TABLE cp_t ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON cp_t TO cp_u USING (g = id AND own = current_setting('cp.me', true));
CREATE POLICY q ON cp_t TO cp_w USING (v > 4);
CREATE TABLE cp_f (i int, j int);
INSERT INTO cp_f SELECT i, i % 1000 FROM generate_series(1, 6) i;
INSERT INTO cp_f VALUES (NULL, 1), (2003, 3);
GRANT ALL ON cp_t, cp_f TO cp_u, cp_w;
VACUUM ANALYZE cp_t, cp_f;
SET ROLE cp_u;
-- The policy's setting is missing: NULL, no row.
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i) FROM cp_f f ORDER BY 1;
SET cp.me = 'me';
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i) FROM cp_f f;
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i) FROM cp_f f ORDER BY 1;
-- Conditions that tell what they see: row 3 is hidden.
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND cp_tell(a.v)) FROM cp_f f;
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND cp_tell(a.v)) FROM cp_f f ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND 10 / (a.v - 3) < 99) FROM cp_f f;
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND 10 / (a.v - 3) < 99) FROM cp_f f ORDER BY 1;
SELECT f.i, EXISTS (SELECT 1 FROM cp_t a WHERE a.g = f.i AND a.v = f.i % 7 AND cp_tell(a.v)) FROM cp_f f ORDER BY 1;
-- Two indexes fit: the policy's, by the class, and the caller's own.
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND a.w = f.j) FROM cp_f f;
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND a.w = f.j) FROM cp_f f ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g + 0 > f.i AND a.w = f.j) FROM cp_f f;
SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g + 0 > f.i AND a.w = f.j) FROM cp_f f ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT sum(a.v) FROM cp_t a WHERE a.g = f.i AND a.v = 5) FROM cp_f f;
SELECT f.i, (SELECT sum(a.v) FROM cp_t a WHERE a.g = f.i AND a.v = 5) FROM cp_f f ORDER BY 1;
-- An order the index gives is kept.
EXPLAIN (COSTS OFF) SELECT f.i, (SELECT a.id FROM cp_t a WHERE a.g + 0 > f.i AND a.v = 5 ORDER BY a.id LIMIT 1) FROM cp_f f;
SELECT f.i, (SELECT a.id FROM cp_t a WHERE a.g + 0 > f.i AND a.v = 5 ORDER BY a.id LIMIT 1) FROM cp_f f ORDER BY 1;
SELECT f.i, (SELECT a.id FROM cp_t a WHERE a.v = f.i % 7 ORDER BY a.id DESC LIMIT 1) FROM cp_f f ORDER BY 1;
SELECT f.i, (SELECT string_agg(z.id::text, ',') FROM (SELECT a.id FROM cp_t a WHERE a.w = f.j ORDER BY a.id DESC) z) FROM cp_f f ORDER BY 1;
RESET ROLE;
-- A kept plan is made again for another role, and for the first one after it.
SET plan_cache_mode = force_generic_plan;
PREPARE cp_q(int) AS SELECT f.i, (SELECT count(*) FROM cp_t a WHERE a.g = f.i AND a.v <> $1) FROM cp_f f ORDER BY 1;
CREATE FUNCTION cp_n(int) RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RETURN (SELECT sum((SELECT count(*) FROM cp_t a WHERE a.g = f.i AND a.v <> $1)) FROM cp_f f); END';
EXPLAIN (COSTS OFF) EXECUTE cp_q(6);
EXECUTE cp_q(6);
SELECT cp_n(6);
SET ROLE cp_u;
EXPLAIN (COSTS OFF) EXECUTE cp_q(6);
EXECUTE cp_q(6);
SELECT cp_n(6);
SET ROLE cp_w;
EXPLAIN (COSTS OFF) EXECUTE cp_q(6);
EXECUTE cp_q(6);
SELECT cp_n(6);
SET ROLE cp_u;
SET cp.me = 'other';
EXECUTE cp_q(6);
SELECT cp_n(6);
RESET ROLE;
EXECUTE cp_q(6);
SELECT cp_n(6);
DEALLOCATE cp_q;
DROP FUNCTION cp_n(int);
DROP TABLE cp_t, cp_f;
DROP FUNCTION cp_tell(int);
DROP ROLE cp_u, cp_w;
