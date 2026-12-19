-- A STABLE function's call with no argument from the row runs for every row it is evaluated
-- for, as PostgreSQL's FuncExpr does: in a target list, in a CASE arm of a filter (the rows that
-- reach it), in a sort's projection. A VOLATILE one the same, a row-dependent argument the same,
-- an IMMUTABLE one folded once at planning. Its NOTICEs count the calls. A filter that compares
-- a column with such a call (of constants) has it run once more as the planner estimates the
-- clause (estimate_expression_value, `ExecCtx::estimate_call`); a prepared statement's at its
-- first EXECUTE; an index scan's key is the call run once at the scan's start, an index-only
-- or a bitmap scan's too, not again on each row it returns (a key matching three rows).
CREATE TABLE a360_sc (id int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sc SELECT g, g * 10 FROM generate_series(1, 5) g;
CREATE INDEX a360_sc_id ON a360_sc (id);
ANALYZE a360_sc;
CREATE FUNCTION a360_s0() RETURNS int STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 's0'; RETURN 2; END $$;
CREATE FUNCTION a360_s1(int) RETURNS int STABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 's1(%)', $1; RETURN $1; END $$;
CREATE FUNCTION a360_v0() RETURNS int VOLATILE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'v0'; RETURN 2; END $$;
CREATE FUNCTION a360_i0() RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'i0'; RETURN 2; END $$;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM a360_sc WHERE id > a360_s0();
SELECT count(*) FROM a360_sc WHERE id > a360_s1(3);
SELECT count(*) FROM a360_sc WHERE id > a360_s0() OR v > 100;
SELECT id + a360_s0() FROM a360_sc ORDER BY id;
SELECT a360_s0() AS s FROM a360_sc WHERE v > 20 ORDER BY id;
SELECT count(*) FROM a360_sc WHERE CASE WHEN id > 3 THEN a360_s0() ELSE 0 END > 1;
SELECT id, a360_s0() AS s FROM a360_sc ORDER BY id DESC LIMIT 2;
SELECT count(*) FROM a360_sc WHERE a360_s1(id) > 3;
SELECT id + a360_v0() FROM a360_sc ORDER BY id;
SELECT id + a360_i0() FROM a360_sc ORDER BY id;
PREPARE a360_sc_p AS SELECT id + a360_s0() FROM a360_sc ORDER BY id;
EXECUTE a360_sc_p;
EXECUTE a360_sc_p;
DEALLOCATE a360_sc_p;
PREPARE a360_sc_q AS SELECT count(*) FROM a360_sc WHERE id > a360_s0();
EXECUTE a360_sc_q;
EXECUTE a360_sc_q;
DEALLOCATE a360_sc_q;
RESET enable_bitmapscan;
RESET enable_indexscan;
SET enable_seqscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT v FROM a360_sc WHERE id = a360_s0();
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
CREATE TABLE a360_sd (id int, k int) WITH (autovacuum_enabled = off);
INSERT INTO a360_sd SELECT g, g % 4 FROM generate_series(1, 12) g;
CREATE INDEX a360_sd_k ON a360_sd (k);
ANALYZE a360_sd;
SELECT count(*) FROM a360_sd WHERE k = a360_s0();
SET enable_indexonlyscan = off;
SET enable_indexscan = off;
SELECT id FROM a360_sd WHERE k = a360_s0() ORDER BY id;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_seqscan;
DROP TABLE a360_sd;
DROP TABLE a360_sc;
DROP FUNCTION a360_s0(), a360_s1(int), a360_v0(), a360_i0();
