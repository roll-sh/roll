-- IN and = ANY as joins: a deeper sub-select reads the parent, the sub-select is no simple one, or it has no FROM
CREATE TABLE t (id int, a int, b int, c int);
INSERT INTO t SELECT i, i % 3, nullif(i % 5, 4), i % 7 FROM generate_series(1, 40) i;
CREATE TABLE u (id int, a int, b int, c int);
INSERT INTO u SELECT i, i % 4, nullif(i % 6, 5), i % 5 FROM generate_series(1, 30) i;
CREATE TABLE w (id int, a int, b int, c int);
INSERT INTO w SELECT i, i % 2, i % 5, i % 3 FROM generate_series(1, 20) i;
ANALYZE t, u, w;
SET max_parallel_workers_per_gather = 0;
CREATE SEQUENCE sq;
CREATE FUNCTION vol(int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$BEGIN PERFORM nextval('sq'); RETURN $1; END$$;
-- A sub-select in the sub-select reads the parent
SELECT count(*), sum(id) FROM t WHERE c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a));
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE EXISTS (SELECT 1 FROM w WHERE w.b = u.a AND w.c = t.a));
SELECT count(*), sum(id) FROM t WHERE c > ANY (SELECT u.b FROM u WHERE u.id < (SELECT max(w.id) FROM w WHERE w.c = t.a AND w.b < u.c));
SELECT count(*), sum(id) FROM t WHERE (b, c) IN (SELECT u.b, t.a FROM u WHERE t.a NOT IN (SELECT w.id FROM w WHERE w.c = u.a));
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u JOIN w ON w.id = u.id WHERE u.a NOT IN (SELECT z.b FROM w z WHERE z.c = t.a AND z.b IS NOT NULL));
SELECT id, (SELECT count(*) FROM t WHERE t.c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT q.a FROM w WHERE w.c <> t.a AND w.b = q.b))) n FROM w q ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a));
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE (b, c) IN (SELECT u.b, t.a FROM u WHERE t.a NOT IN (SELECT w.id FROM w WHERE w.c = u.a));
-- DISTINCT, LIMIT, a set operation or a window in it, reading the parent
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT DISTINCT ON (u.a) u.b FROM u WHERE u.c <> t.a ORDER BY u.a, u.id DESC);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE u.a = t.a ORDER BY u.id DESC LIMIT 3);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE u.a = t.a UNION SELECT w.b FROM w WHERE w.c = t.a);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE u.a = t.a UNION ALL SELECT w.b FROM w WHERE w.c = t.a);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT row_number() OVER (ORDER BY u.id) FROM u WHERE u.a = t.a);
SELECT count(*), sum(id) FROM t WHERE c NOT IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a AND u.b IS NOT NULL);
SELECT id, (SELECT count(*) FROM t WHERE t.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a AND u.c <> q.b)) n FROM w q ORDER BY 1;
SELECT t.id, u.id FROM t LEFT JOIN u ON u.id = t.id AND u.b IN (SELECT DISTINCT w.b FROM w WHERE w.c = u.a) WHERE t.id < 12 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c IN (SELECT u.b FROM u WHERE u.a = t.a ORDER BY u.id DESC LIMIT 3);
-- A DISTINCT of nothing but values from outside ends at its first row
SELECT id, (SELECT count(*) FROM t WHERE t.a IN (SELECT DISTINCT q.a FROM u JOIN w ON u.a = w.c WHERE w.b NOT IN (SELECT z.id FROM t z WHERE z.c = u.b OFFSET 0))) n FROM w q ORDER BY 1;
SELECT DISTINCT 1 one, 'x' x FROM t, u;
SELECT count(*) FROM (SELECT DISTINCT 1 FROM t WHERE id < 0) s;
EXPLAIN (COSTS OFF) SELECT id, (SELECT count(*) FROM t WHERE t.a IN (SELECT DISTINCT q.a FROM u WHERE u.b < 3)) n FROM w q;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT 1 FROM t;
-- Without FROM
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT t.a);
SELECT count(*), sum(id) FROM t WHERE (b, c) IN (SELECT t.a, t.a + 1);
SELECT count(*), sum(id) FROM t WHERE c > ANY (SELECT t.b + 1);
SELECT id, (SELECT count(*) FROM t WHERE t.a IN (SELECT q.a + t.b)) n FROM w q WHERE id < 5 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c IN (SELECT t.a);
-- A user function's call in its WHERE is an expression like others
CREATE FUNCTION stb(int) RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RETURN $1; END$$;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c IN (SELECT u.b FROM u WHERE stb(u.a) > t.a);
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c IN (SELECT u.b FROM u WHERE stb(u.a) > 1 AND u.a > t.a);
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.b = t.c AND stb(u.a) > 1);
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE u.b = t.c AND stb(u.a) > t.a);
EXPLAIN (COSTS OFF) SELECT id, (SELECT count(*) FROM t WHERE t.id IN (SELECT u.id FROM u WHERE stb(u.a) <= q.a)) FROM w q;
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE stb(u.a) > t.a);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT u.b FROM u WHERE stb(u.a) > 1 AND u.a > t.a);
SELECT count(*), sum(id) FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.b = t.c AND stb(u.a) > 1);
SELECT count(*), sum(id) FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE u.b = t.c AND stb(u.a) > t.a);
SELECT id, (SELECT count(*) FROM t WHERE t.id IN (SELECT u.id FROM u WHERE stb(u.a) <= q.a)) FROM w q ORDER BY 1;
-- What stays a SubPlan: a volatile test, a left side of another query alone; a volatile WHERE runs per row
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE vol(c) IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
EXPLAIN (COSTS OFF) SELECT id, (SELECT count(*) FROM t WHERE q.a IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a)) n FROM w q;
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT DISTINCT u.b FROM u WHERE vol(u.a) > t.a);
SELECT count(*), sum(id) FROM t WHERE c IN (SELECT vol(t.a));
-- Not a join in 18.6 either: under OR or NOT, in a select list, of the nullable side's columns in an ON clause of the other side; and one whose parent is the query after next
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a) OR id = 1;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE NOT (c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a)));
EXPLAIN (COSTS OFF) SELECT id, c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a) FROM t;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t LEFT JOIN w ON w.id = t.id AND t.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
SELECT count(*), sum(w.id) FROM t LEFT JOIN w ON w.id = t.id AND w.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > w.a);
EXPLAIN (COSTS OFF) SELECT count(*) FROM t LEFT JOIN w ON w.id = t.id AND w.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
SELECT count(*), sum(w.id) FROM t LEFT JOIN w ON w.id = t.id AND t.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
SELECT count(*), sum(w.id) FROM t LEFT JOIN w ON w.id = t.id AND w.c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a);
SELECT count(*), sum(t.id) FROM w LEFT JOIN t ON w.id = t.id WHERE coalesce(t.c, 1) IN (SELECT DISTINCT u.b FROM u WHERE u.a > coalesce(t.a, 0));
SELECT count(*), sum(id) FROM t WHERE (c, random() < 2) IN (SELECT DISTINCT u.b, true FROM u WHERE u.a > t.a);
-- Changes by such a condition
BEGIN;
DELETE FROM t WHERE c IN (SELECT DISTINCT u.b FROM u WHERE u.a > t.a) AND id < 9 RETURNING id;
UPDATE t SET b = 9 FROM w WHERE w.id = t.id AND t.c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT z.b FROM w z WHERE z.c <> t.a)) AND t.id < 9 RETURNING t.id;
ROLLBACK;
-- Row security and a barrier view: what a hidden row holds isn't told
CREATE FUNCTION tell(int) RETURNS boolean LANGUAGE plpgsql STABLE COST 0.0001 AS $$BEGIN RAISE NOTICE 'told %', $1; RETURN true; END$$;
CREATE ROLE a373_in;
GRANT SELECT ON t, u, w TO a373_in;
ALTER TABLE u ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON u USING (id <= 3);
CREATE VIEW bar WITH (security_barrier) AS SELECT * FROM w WHERE id <= 2;
GRANT SELECT ON bar TO a373_in;
SET ROLE a373_in;
SELECT count(*), sum(id) FROM t WHERE id < 3 AND c IN (SELECT DISTINCT u.b FROM u WHERE u.a >= t.a AND tell(u.id));
SELECT count(*), sum(id) FROM t WHERE c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a));
EXPLAIN (COSTS OFF) SELECT count(*) FROM t WHERE c = ANY (SELECT u.b FROM u WHERE u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a));
SELECT count(*), sum(id) FROM t WHERE id < 3 AND c = ANY (SELECT u.b FROM u WHERE tell(u.id) AND u.a <> ALL (SELECT w.b FROM w WHERE w.c <> t.a));
SELECT count(*), sum(id) FROM t WHERE id < 3 AND c IN (SELECT DISTINCT bar.b FROM bar WHERE bar.a <= t.a AND tell(bar.id));
RESET ROLE;
DROP OWNED BY a373_in;
DROP ROLE a373_in;
