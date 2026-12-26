-- A STABLE function's call as an index scan's run-time key runs once as the scan starts (and
-- at each rescan), however many rows the scan checks its conditions on: a text key, whose
-- range a btree doesn't apply as exactly as an integer's (the scan checks the condition on each
-- row it returns), in a plain, an index-only and a bitmap scan over three matching rows; and an
-- inner index scan of a nested loop keyed by a call of the outer row's column (once a rescan);
-- GiST and SP-GiST index scans' keys (methods whose scans' keys are evaluated as they open),
-- an exact operator's: once; and a hash index's, whose every row PostgreSQL re-checks with the
-- condition as written, the call run again (its recheck evaluates the original condition), in
-- an index and a bitmap heap scan; and the SP-GiST key's bitmap heap scan (once).
-- Its NOTICEs count the calls; a constant argument's call runs once more as the planner
-- estimates the clause.
CREATE TABLE a360_sk (id int, s text) WITH (autovacuum_enabled = off);
INSERT INTO a360_sk SELECT g, 'k' || (g % 4) FROM generate_series(1, 12) g;
CREATE INDEX a360_sk_s ON a360_sk (s);
ANALYZE a360_sk;
CREATE TABLE a360_sko (v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sko VALUES (1), (2);
ANALYZE a360_sko;
CREATE FUNCTION a360_t0() RETURNS text STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 't0'; RETURN 'k2'; END $$;
CREATE FUNCTION a360_t1(int) RETURNS text STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 't1(%)', $1; RETURN 'k' || $1; END $$;
SET enable_seqscan = off;
SELECT count(*) FROM a360_sk WHERE s = a360_t0();
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT id FROM a360_sk WHERE s = a360_t0() ORDER BY id;
RESET enable_bitmapscan;
SET enable_indexscan = off;
SELECT id FROM a360_sk WHERE s = a360_t0() ORDER BY id;
RESET enable_indexscan;
RESET enable_indexonlyscan;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SELECT o.v, count(*) FROM a360_sko o JOIN a360_sk k ON k.s = a360_t1(o.v) GROUP BY o.v ORDER BY o.v;
RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;
CREATE TABLE a360_skp (id int, p point) WITH (autovacuum_enabled = off);
INSERT INTO a360_skp SELECT g, point(g, g) FROM generate_series(1, 12) g;
CREATE INDEX a360_skp_p ON a360_skp USING gist (p);
ANALYZE a360_skp;
CREATE FUNCTION a360_b0() RETURNS box STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'b0'; RETURN box '(3,3),(6,6)'; END $$;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
EXPLAIN (COSTS OFF) SELECT id FROM a360_skp WHERE p <@ a360_b0();
SELECT id FROM a360_skp WHERE p <@ a360_b0() ORDER BY id;
CREATE INDEX a360_skp_q ON a360_skp USING spgist (p);
DROP INDEX a360_skp_p;
EXPLAIN (COSTS OFF) SELECT id FROM a360_skp WHERE p <@ a360_b0();
SELECT id FROM a360_skp WHERE p <@ a360_b0() ORDER BY id;
CREATE INDEX a360_sk_h ON a360_sk USING hash (s);
DROP INDEX a360_sk_s;
EXPLAIN (COSTS OFF) SELECT id FROM a360_sk WHERE s = a360_t0();
SELECT id FROM a360_sk WHERE s = a360_t0() ORDER BY id;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;
SET enable_indexscan = off;
EXPLAIN (COSTS OFF) SELECT id FROM a360_sk WHERE s = a360_t0();
SELECT id FROM a360_sk WHERE s = a360_t0() ORDER BY id;
EXPLAIN (COSTS OFF) SELECT id FROM a360_skp WHERE p <@ a360_b0();
SELECT id FROM a360_skp WHERE p <@ a360_b0() ORDER BY id;
RESET enable_indexscan;
RESET enable_seqscan;
DROP TABLE a360_sk, a360_sko, a360_skp;
DROP FUNCTION a360_t0(), a360_t1(int), a360_b0();
