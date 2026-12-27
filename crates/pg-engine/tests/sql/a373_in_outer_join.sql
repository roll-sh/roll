-- IN and = ANY over a sub-select with an outer, semi or anti join that reads the parent: a LATERAL subquery of the query
CREATE TABLE t (id int PRIMARY KEY, a int, b int, s text);
INSERT INTO t SELECT i, i % 7, nullif(i % 5, 4), 'm' || i % 4 FROM generate_series(1, 60) i;
CREATE TABLE f (id int, k int, m text);
INSERT INTO f SELECT i, nullif(i % 9, 8), 'm' || i % 5 FROM generate_series(1, 50) i;
CREATE TABLE w (k int, n int);
INSERT INTO w SELECT i % 6, i FROM generate_series(1, 20) i;
ANALYZE t, f, w;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE t.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k));
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE t.id IN (SELECT f.id FROM f WHERE NOT EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k));
SELECT count(*), sum(id) FROM t WHERE t.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k));
SELECT count(*), sum(id) FROM t WHERE t.id IN (SELECT f.id FROM f WHERE NOT EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k));
SELECT count(*), sum(id) FROM t WHERE t.b < ANY (SELECT f.k FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k AND g.id > t.id));
SELECT count(*), sum(id) FROM t WHERE t.a IN (SELECT coalesce(w.k, 3) FROM f LEFT JOIN w ON w.k = f.k AND w.n > t.id WHERE f.id < 9);
SELECT count(*), sum(id) FROM t WHERE (t.a, t.b) IN (SELECT f.k, w.k FROM f JOIN w ON w.n = f.id WHERE f.id IN (SELECT g.id FROM f g WHERE g.m = t.s));
SELECT count(*), sum(id) FROM t WHERE t.a IN (SELECT DISTINCT w.k FROM w WHERE w.n <= t.id) AND t.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k));
SELECT id, (SELECT count(*) FROM t x WHERE x.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = x.s AND g.k = f.k AND g.id <> t.id))) FROM t WHERE id < 6 ORDER BY 1;
SELECT t.id, w.n FROM w LEFT JOIN t ON t.id = w.n AND t.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k)) WHERE w.n < 12 ORDER BY 2;
-- The parent read in the WHERE clause above the join alone: merged into the query
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE t.a IN (SELECT f.k FROM f JOIN w ON w.n = f.id WHERE f.id > t.id);
BEGIN;
DELETE FROM t WHERE id < 20 AND t.id IN (SELECT f.id FROM f WHERE EXISTS (SELECT 1 FROM f g WHERE g.m = t.s AND g.k = f.k)) RETURNING id;
ROLLBACK;
