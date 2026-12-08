-- Agent 362: a grouping that runs sorted orders its keys under their collations, as the Sort
-- PostgreSQL 18.6 puts below a GroupAggregate does: the groups come in the collation's order,
-- a group's rows in the sort's, and of values a nondeterministic collation finds equal the
-- group shows the first in that order. (Found by agent 361: the keys were sorted by bytes.)
CREATE COLLATION a362_ci (provider = icu, locale = '@colStrength=secondary', deterministic = false);
CREATE TYPE a362_mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE a362_gc (id int, x text COLLATE a362_ci, y text COLLATE "en-x-icu", m a362_mood, n int);
INSERT INTO a362_gc
  SELECT i,
         (ARRAY['abc', 'ABC', 'Abc', 'def', 'DEF', 'ghi', 'b', 'B', 'a', 'Z'])[1 + (i * 7) % 10],
         (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Cherry', 'a', 'B', 'c', 'D'])[1 + (i * 3) % 10],
         (ARRAY['happy', 'sad', 'ok'])[1 + i % 3]::a362_mood,
         i % 4
  FROM generate_series(1, 400) i;
INSERT INTO a362_gc VALUES (401, NULL, NULL, NULL, 1), (402, 'abc', NULL, 'ok', 2), (403, NULL, 'apple', 'sad', 3);
ANALYZE a362_gc;
SET enable_hashagg = off;
-- the groups' order, the value a group shows, its rows' order
EXPLAIN (COSTS OFF) SELECT x, count(*), md5(string_agg(id::text, ',')) FROM a362_gc GROUP BY x;
SELECT x, count(*), md5(string_agg(id::text, ',')) FROM a362_gc GROUP BY x;
SELECT x, count(*), string_agg(x, ',') FROM a362_gc WHERE id <= 24 GROUP BY x ORDER BY x;
EXPLAIN (COSTS OFF) SELECT y, count(*), md5(string_agg(id::text, ',')) FROM a362_gc GROUP BY y;
SELECT y, count(*), md5(string_agg(id::text, ',')) FROM a362_gc GROUP BY y;
SELECT y, x, count(*), min(id) FROM a362_gc GROUP BY y, x;
SELECT x, y, count(*), min(id) FROM a362_gc GROUP BY x, y;
SELECT y FROM a362_gc GROUP BY y;
-- descending, and an expression key
SELECT y, count(*) FROM a362_gc GROUP BY y ORDER BY y DESC;
SELECT x || '' AS k, count(*) FROM a362_gc GROUP BY 1;
SELECT upper(y) COLLATE "en-x-icu" AS k, count(*), min(y) FROM a362_gc GROUP BY 1;
-- aggregates that need their rows sorted: DISTINCT, ORDER BY
SELECT y, count(DISTINCT n), string_agg(DISTINCT x, ',') FROM a362_gc GROUP BY y;
SELECT x, md5(string_agg(id::text, ',' ORDER BY id DESC)), count(DISTINCT y) FROM a362_gc GROUP BY x;
SELECT y, string_agg(x, ',' ORDER BY x, id) FROM a362_gc WHERE id <= 30 GROUP BY y;
SELECT n, string_agg(DISTINCT y, ','), count(DISTINCT m) FROM a362_gc GROUP BY n;
SELECT string_agg(DISTINCT y, ','), string_agg(DISTINCT x, ',') FROM a362_gc;
-- the key's collation through a subquery and a join
SELECT k, count(*) FROM (SELECT y AS k, id FROM a362_gc WHERE id <= 200 OFFSET 0) s GROUP BY k;
SELECT a.y, count(*) FROM a362_gc a JOIN a362_gc b ON a.id = b.id + 1 WHERE a.id <= 100 GROUP BY a.y;
-- grouping sets
SELECT x, y, count(*) FROM a362_gc WHERE id <= 60 GROUP BY ROLLUP (x, y);
SELECT x, y, count(*) FROM a362_gc WHERE id <= 60 GROUP BY GROUPING SETS ((y), (x), ());
SELECT y, n, count(*) FROM a362_gc GROUP BY CUBE (y, n);
-- the key a subtotal shows: its last finer group's first row's (numerics that are equal
-- and look different; nodeAgg projects every set's group from grp_firstTuple)
CREATE TABLE a362_gn (id int, n numeric, y int, z int);
INSERT INTO a362_gn VALUES (1, 1.0, 1, 1), (2, 1.00, 2, 1), (3, 1.000, 3, 1), (4, 1.0000, 3, 2), (5, 2, 1, 1), (6, 2.0, 1, 2), (7, 2.00, 4, 1), (8, NULL, 1, 1);
SELECT n, y, count(*), min(id) FROM a362_gn GROUP BY ROLLUP (n, y);
SELECT n, y, z, count(*), min(id) FROM a362_gn GROUP BY ROLLUP (n, y, z);
SELECT n, y, count(*), min(id) FROM a362_gn GROUP BY GROUPING SETS ((n, y), (n));
SELECT n, y, count(*) FROM a362_gn GROUP BY CUBE (n, y);
SELECT n, count(*) FROM a362_gn GROUP BY n;
DROP TABLE a362_gn;
-- sorted runs on disk
SET work_mem = '64kB';
INSERT INTO a362_gc SELECT i, x || (i % 50), y || (i % 70), m, n FROM a362_gc, generate_series(1000, 1040) i WHERE id <= 400;
ANALYZE a362_gc;
SELECT count(*), md5(string_agg(y || ':' || c, ',')) FROM (SELECT y, count(*)::text AS c FROM a362_gc GROUP BY y OFFSET 0) g;
SELECT count(*), md5(string_agg(coalesce(x, '-') || ':' || c || ':' || f, ',')) FROM (SELECT x, count(*)::text AS c, min(id)::text AS f FROM a362_gc GROUP BY x OFFSET 0) g;
RESET work_mem;
-- an enum key (its own order, not its labels')
SELECT m, count(*) FROM a362_gc GROUP BY m;
-- (with aggregates that sort their rows, and under a rollup: sorts the grouping makes)
SELECT m, md5(string_agg(id::text, ',' ORDER BY id DESC)), count(DISTINCT n) FROM a362_gc GROUP BY m;
SELECT m, n, count(*) FROM a362_gc WHERE id <= 403 GROUP BY ROLLUP (m, n);
SELECT n, m, count(*) FROM a362_gc WHERE id <= 403 GROUP BY GROUPING SETS ((n, m), (m));
-- (two keys of one grouping, each under its own order: the collation's and the enum's)
SELECT y, m, md5(string_agg(id::text, ',' ORDER BY id DESC)) FROM a362_gc WHERE id <= 403 GROUP BY y, m;
SELECT m, y, count(DISTINCT n), md5(string_agg(id::text, ',' ORDER BY id DESC)) FROM a362_gc WHERE id <= 403 GROUP BY m, y;
RESET enable_hashagg;
-- the planner's choices over a column under a deterministic collation that doesn't sort by
-- bytes: its clauses move below the grouping as any column's do
CREATE INDEX a362_gc_y ON a362_gc (y);
ANALYZE a362_gc;
EXPLAIN SELECT y, count(*) FROM a362_gc GROUP BY y;
EXPLAIN SELECT DISTINCT y FROM a362_gc;
EXPLAIN SELECT y, count(*) FROM a362_gc GROUP BY y HAVING y = 'apple';
EXPLAIN SELECT y, count(*) FROM a362_gc GROUP BY y HAVING upper(y) = 'APPLE';
EXPLAIN SELECT y, count(*) FROM a362_gc GROUP BY y HAVING y <> 'a';
SELECT y, count(*) FROM a362_gc GROUP BY y HAVING y <> 'a' AND upper(y) LIKE 'A%';
DROP INDEX a362_gc_y;
-- hashed: the keys' collations decide the groups, not their order
SET enable_sort = off;
SELECT count(*), sum(c) FROM (SELECT x, count(*) AS c FROM a362_gc WHERE id <= 403 GROUP BY x OFFSET 0) g;
RESET enable_sort;
DROP TABLE a362_gc;
DROP TYPE a362_mood;
DROP COLLATION a362_ci;
