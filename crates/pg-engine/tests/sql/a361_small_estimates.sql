-- Small plan differences from PostgreSQL 18.6 (agent 361). A restriction whose other side is a VOLATILE
-- value is still "column op value not known" (get_restriction_variable: var_eq_non_const, 1 / distinct), not
-- the default. A field of ROW(..)::composite is that item of the constructor (eval_const_expressions folds a
-- FieldSelect of a RowExpr: the other items aren't computed). And a GROUP BY key that a pulled-up subquery's
-- select list computes is costed in the grouping's target list too, once a group.
CREATE TABLE a361m_t (id int PRIMARY KEY, v int, n numeric, t text, e int2) WITH (autovacuum_enabled = off);
INSERT INTO a361m_t SELECT g, CASE WHEN g % 10 < 9 THEN 3 ELSE g END, g % 7 + 0.5, 't' || g, g % 7 FROM generate_series(1, 2000) g;
CREATE INDEX a361m_v ON a361m_t (v);
ANALYZE a361m_t;
CREATE TYPE a361m_pair AS (a int, b numeric);
CREATE FUNCTION a361m_w() RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN 3; END $$;
SET max_parallel_workers_per_gather = 0;
-- A VOLATILE value: 1 / distinct, the key's one row, <>, a built-in, either side, an expression over it.
EXPLAIN SELECT * FROM a361m_t WHERE v = a361m_w();
EXPLAIN SELECT * FROM a361m_t WHERE id = a361m_w();
EXPLAIN SELECT * FROM a361m_t WHERE v <> a361m_w();
EXPLAIN SELECT * FROM a361m_t WHERE v < a361m_w();
EXPLAIN SELECT * FROM a361m_t WHERE v = (random() * 10)::int;
EXPLAIN SELECT * FROM a361m_t WHERE a361m_w() = v;
EXPLAIN SELECT * FROM a361m_t WHERE v = a361m_w() + 1;
-- A field of a row constructor cast to a composite.
EXPLAIN (VERBOSE) SELECT (ROW(id, n)::a361m_pair).b FROM a361m_t;
EXPLAIN (VERBOSE) SELECT (ROW(id + 1, n)::a361m_pair).a FROM a361m_t;
EXPLAIN SELECT (ROW(id, t)::a361m_pair).b FROM a361m_t;
EXPLAIN (VERBOSE) SELECT (ROW(id, random())::a361m_pair).a FROM a361m_t;
EXPLAIN (VERBOSE) SELECT * FROM a361m_t WHERE (ROW(id, n)::a361m_pair).a = 5;
SELECT (ROW(id, t)::a361m_pair).a FROM a361m_t WHERE id = 1;
SELECT (ROW(id, 1 / (id - 1))::a361m_pair).a FROM a361m_t WHERE id = 1;
-- A key computed by a pulled-up subquery's select list.
EXPLAIN SELECT x, count(*) FROM (SELECT e + 1 AS x FROM a361m_t) s GROUP BY x;
EXPLAIN SELECT x FROM (SELECT e + 1 AS x FROM a361m_t) s GROUP BY x;
EXPLAIN SELECT e + 1 AS x, count(*) FROM a361m_t GROUP BY e + 1;
EXPLAIN SELECT x, y, count(*) FROM (SELECT e + 1 AS x, id % 3 AS y FROM a361m_t) s GROUP BY x, y;
-- A converted arm reading the other arm's table: the relations named in the arms' order.
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT e FROM a361m_t UNION SELECT id FROM a361m_t ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM a361m_t UNION SELECT e FROM a361m_t ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT e FROM a361m_t INTERSECT SELECT id + 0 FROM a361m_t ORDER BY 1;
RESET enable_hashagg;
