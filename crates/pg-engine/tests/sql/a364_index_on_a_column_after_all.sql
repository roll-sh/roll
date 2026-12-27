-- An index on an expression that is simplified to a column alone: it is found for the column's conditions, but holds no
-- column an index-only scan could give.
CREATE FUNCTION same(i int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT i';
CREATE FUNCTION same_box(b box) RETURNS box LANGUAGE sql IMMUTABLE AS 'SELECT b';
CREATE TABLE t (id int, v text);
INSERT INTO t SELECT g, 'v' || g FROM generate_series(1, 2000) g;
CREATE INDEX t_same ON t (same(id));
CREATE TABLE b (id int, x box);
INSERT INTO b SELECT g, box(point(g, g), point(g + 1, g + 1)) FROM generate_series(1, 2000) g;
CREATE INDEX b_same ON b USING gist (same_box(x));
VACUUM ANALYZE t, b;
EXPLAIN (COSTS OFF) SELECT id FROM t WHERE id = 7;
SELECT id FROM t WHERE id = 7;
EXPLAIN (COSTS OFF) SELECT id FROM t WHERE same(id) = 7;
SELECT id FROM t WHERE same(id) = 7;
SELECT id, v FROM t WHERE id BETWEEN 5 AND 7 ORDER BY id;
SELECT count(id), sum(id) FROM t WHERE id < 100;
SELECT x FROM b WHERE x && box '((3,3),(3.5,3.5))' ORDER BY id;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(id), max(id) FROM t;
SELECT id FROM t ORDER BY id LIMIT 3;
SELECT x FROM b WHERE x && box '((3,3),(3.5,3.5))' ORDER BY id;
-- With the column stored beside it, one does.
CREATE INDEX t_both ON t (same(id), id);
CREATE INDEX t_with ON t (same(id)) INCLUDE (id, v);
VACUUM t;
DROP INDEX t_same;
SELECT id FROM t WHERE id = 7;
SELECT id, v FROM t WHERE id = 7;
DROP TABLE t, b;
DROP FUNCTION same(int), same_box(box);
