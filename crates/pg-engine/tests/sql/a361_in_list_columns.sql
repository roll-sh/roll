-- An IN list with values that read the level's columns, as PostgreSQL 18.6's parser makes it (agent 361):
-- transformAExprIn puts the values that read no column into one array when they are more than one, and
-- compares the others one by one, ORed after it (NOT IN: `<> ALL`, the `<>`s ANDed); with one other value or
-- none, every value is compared by itself in the list's order. roll made one `= ANY (ARRAY[..])` of them
-- all: another text, a dearer filter, and no index path for the comparisons with columns.
CREATE TABLE a361i_t (id int PRIMARY KEY, v int, e int2, b bigint, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361i_t SELECT g, CASE WHEN g % 10 < 9 THEN 3 ELSE g END, g % 7, g * 2, 't' || g % 50 FROM generate_series(1, 2000) g;
CREATE INDEX a361i_v ON a361i_t (v);
ANALYZE a361i_t;
CREATE FUNCTION a361i_w() RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN 3; END $$;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT * FROM a361i_t WHERE v IN (id, 5);
EXPLAIN SELECT * FROM a361i_t WHERE v IN (id, 5, 7);
EXPLAIN SELECT * FROM a361i_t WHERE v IN (5, id, 7, e);
EXPLAIN SELECT * FROM a361i_t WHERE v IN (id, e);
EXPLAIN SELECT * FROM a361i_t WHERE v NOT IN (id, 5, 7);
EXPLAIN SELECT * FROM a361i_t WHERE v NOT IN (id, 5);
-- Another type among them: the common type, the array's too.
EXPLAIN SELECT * FROM a361i_t WHERE v IN (b, 5, 7);
EXPLAIN SELECT * FROM a361i_t WHERE t IN ('t1', 't2', t || 'x');
-- Values not constants that read no column: in the array.
EXPLAIN SELECT * FROM a361i_t WHERE v IN (a361i_w(), 5);
EXPLAIN SELECT * FROM a361i_t WHERE v IN (a361i_w(), 5, id);
-- A join's other side is a column of the level too.
EXPLAIN SELECT * FROM a361i_t a JOIN a361i_t b ON a.id = b.id WHERE a.v IN (b.v, 5, 7);
-- An outer query's column isn't the level's: it stays in the array.
EXPLAIN SELECT * FROM a361i_t a WHERE EXISTS (SELECT 1 FROM a361i_t b WHERE b.v IN (a.e, 5, 7) AND b.id = a.id);
-- Rows.
SELECT count(*) FROM a361i_t WHERE v IN (id, 5, 7);
SELECT count(*) FROM a361i_t WHERE v NOT IN (id, 5, 7);
SELECT count(*) FROM a361i_t WHERE v IN (id, NULL, 7);
SELECT count(*) FROM a361i_t WHERE v NOT IN (id, NULL, 7);
SELECT count(*) FROM a361i_t WHERE NULLIF(v, 3) IN (id, 5, 7) IS NULL;
