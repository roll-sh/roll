-- A STABLE function's call in a clause is run by the planner to estimate it (agent 361): PostgreSQL 18.6's
-- estimate_expression_value evaluates a call of constants that isn't volatile, so a NOTICE the function
-- raises shows under a plain EXPLAIN, the rows are those of the value it returns (900 of 1,000 here, 10 for a
-- value not known), and a statement that runs the call as an index key calls it twice: the planner's, the
-- executor's. One call a clause; a VOLATILE function and a call over a column are never run for an estimate.
CREATE TABLE a361f_t (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);
INSERT INTO a361f_t SELECT g, CASE WHEN g % 10 < 9 THEN 3 ELSE g END FROM generate_series(1, 1000) g;
CREATE INDEX a361f_v ON a361f_t (v);
ANALYZE a361f_t;
CREATE FUNCTION a361f_k() RETURNS int LANGUAGE plpgsql STABLE AS $$ BEGIN RAISE NOTICE 'a361f_k called'; RETURN 3; END $$;
CREATE FUNCTION a361f_a(x int) RETURNS int LANGUAGE plpgsql STABLE AS $$ BEGIN RAISE NOTICE 'a361f_a(%) called', x; RETURN x + 1; END $$;
CREATE FUNCTION a361f_s() RETURNS int LANGUAGE sql STABLE AS $$ SELECT max(v) FROM a361f_t WHERE id < 5 $$;
CREATE FUNCTION a361f_w() RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN RAISE NOTICE 'a361f_w called'; RETURN 3; END $$;
SET max_parallel_workers_per_gather = 0;
-- Under EXPLAIN: one call, and the value's rows.
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_k();
EXPLAIN SELECT * FROM a361f_t WHERE id = a361f_k();
EXPLAIN SELECT * FROM a361f_t WHERE v < a361f_k();
-- A constant argument; a SQL function that reads a table.
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_a(2);
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_s();
-- A call a clause, an expression over one run once.
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_k() AND id < a361f_k() * 100;
-- Never: a VOLATILE function, a call over a column.
EXPLAIN (COSTS OFF) SELECT * FROM a361f_t WHERE v = a361f_w();
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_a(id) AND id < 3;
-- Run: the planner's call and the index key's.
SELECT count(*) FROM a361f_t WHERE id = a361f_k();
PREPARE a361f_p AS SELECT count(*) FROM a361f_t WHERE id = a361f_k();
EXECUTE a361f_p;
DEALLOCATE a361f_p;
-- The transaction's own change is what the planner's call reads.
CREATE TABLE a361f_c (x int);
INSERT INTO a361f_c VALUES (10);
CREATE FUNCTION a361f_r() RETURNS int LANGUAGE plpgsql STABLE AS $$ DECLARE r int; BEGIN SELECT x INTO r FROM a361f_c; RAISE NOTICE 'a361f_r reads %', r; RETURN r; END $$;
BEGIN;
UPDATE a361f_c SET x = 3;
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_r();
SELECT count(*) FROM a361f_t WHERE id = a361f_r();
ROLLBACK;
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_r();
-- A call that raises fails the planning; one the planner doesn't estimate (the select list, a sort key, a
-- clause folded away) doesn't.
CREATE FUNCTION a361f_e() RETURNS int LANGUAGE plpgsql STABLE AS $$ BEGIN RAISE NOTICE 'a361f_e called'; RETURN 1 / 0; END $$;
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_e();
SELECT count(*) FROM a361f_t WHERE v = a361f_e();
EXPLAIN SELECT * FROM a361f_t WHERE v = a361f_e() AND false;
EXPLAIN (COSTS OFF) SELECT a361f_e() FROM a361f_t WHERE id = 1;
EXPLAIN (COSTS OFF) SELECT * FROM a361f_t WHERE id = 1 ORDER BY a361f_e();
-- A prepared statement without parameters: planned once, then run; with one: five plans of its own, the
-- generic one, then run.
PREPARE a361f_p2 AS SELECT count(*) FROM a361f_t WHERE id = a361f_k();
EXECUTE a361f_p2;
EXECUTE a361f_p2;
EXECUTE a361f_p2;
DEALLOCATE a361f_p2;
PREPARE a361f_q(int) AS SELECT count(*) FROM a361f_t WHERE id = a361f_k() AND v = $1;
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
EXECUTE a361f_q(3);
DEALLOCATE a361f_q;
