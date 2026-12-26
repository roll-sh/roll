-- A grouping's or a DISTINCT's key served by an index's order when the key isn't a plain column (agent 361):
-- the index's expression (`k + 1`), or a column under the collation a COLLATE gives it, which an index keyed
-- `c COLLATE "C"` orders (over a column of a nondeterministic collation too: under "C" equal values are the
-- same bytes). PostgreSQL 18.6 groups the index scan's rows as they come; roll took such an index for an
-- ORDER BY but sorted for the grouping. With hashing on both hash.
CREATE COLLATION a361x_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a361x_t (id int, c text COLLATE a361x_ci, d text, k int) WITH (autovacuum_enabled = off);
INSERT INTO a361x_t SELECT g, CASE WHEN g % 2 = 0 THEN 'v' ELSE 'V' END || (g % 500), 'd' || g % 300, g % 300 FROM generate_series(1, 20000) g;
CREATE INDEX a361x_cc ON a361x_t ((c COLLATE "C"));
CREATE INDEX a361x_dc ON a361x_t (d COLLATE "C");
CREATE INDEX a361x_k1 ON a361x_t ((k + 1));
VACUUM (ANALYZE) a361x_t;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT DISTINCT c COLLATE "C" FROM a361x_t;
EXPLAIN (COSTS OFF) SELECT c COLLATE "C", count(*) FROM a361x_t GROUP BY c COLLATE "C";
EXPLAIN (COSTS OFF) SELECT DISTINCT d COLLATE "C" FROM a361x_t;
EXPLAIN (COSTS OFF) SELECT d COLLATE "C", count(*) FROM a361x_t GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT DISTINCT k + 1 FROM a361x_t;
EXPLAIN (COSTS OFF) SELECT k + 1, count(*) FROM a361x_t GROUP BY 1;
-- Costed: the grouping over the index scan.
EXPLAIN SELECT DISTINCT d COLLATE "C" FROM a361x_t;
EXPLAIN SELECT d COLLATE "C", count(*) FROM a361x_t GROUP BY 1;
-- Another collation than the index's, another expression: sorted.
EXPLAIN (COSTS OFF) SELECT DISTINCT d COLLATE "POSIX" FROM a361x_t;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a361x_t;
EXPLAIN (COSTS OFF) SELECT k + 2, count(*) FROM a361x_t GROUP BY 1;
-- Rows: under "C" the two cases of a value are two values.
SELECT count(*) FROM (SELECT DISTINCT c COLLATE "C" FROM a361x_t) s;
SELECT count(*) FROM (SELECT DISTINCT c FROM a361x_t) s;
SELECT md5(string_agg(x || ':' || n, ',')) FROM (SELECT c COLLATE "C" AS x, count(*) AS n FROM a361x_t GROUP BY c COLLATE "C") s;
SELECT sum(x), count(*) FROM (SELECT DISTINCT k + 1 AS x FROM a361x_t) s;
SELECT * FROM (SELECT k + 1 AS x, count(*) AS n FROM a361x_t GROUP BY 1) s ORDER BY x LIMIT 3;
RESET enable_hashagg;
EXPLAIN (COSTS OFF) SELECT DISTINCT c COLLATE "C" FROM a361x_t;
