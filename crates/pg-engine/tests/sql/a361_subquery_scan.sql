-- A FROM subquery's grouping and the query's ORDER BY and WHERE (agent 361; both found by agent 362).
-- (1) A subquery planned apart has its GROUP BY's own pathkeys, ascending: an ORDER BY above it in another
-- direction is no order its sorted grouping gives, so the cheapest grouping (hashed, with enable_sort off) is
-- sorted on top. roll let the outer ORDER BY, whatever its direction, pick the subquery's sorted grouping: a
-- GroupAggregate over a Sort where PostgreSQL has a Sort over a HashAggregate, and an array_agg's elements in
-- another order.
-- (2) A WHERE over a subquery that keeps its level (OFFSET 0) is the Subquery Scan's Filter; under an ORDER BY
-- roll showed the scan without it.
-- (3) cost_subqueryscan charges a Subquery Scan nothing when the query reads the subquery's columns as they
-- are (trivial_pathtarget: every column, each first named in the subquery's order, no qual), though the scan
-- shows when it computes expressions over them. roll charged every shown scan cpu_tuple_cost a row.
CREATE TABLE a361s_t (id int, k int, j int, t text, f float8) WITH (autovacuum_enabled = off);
INSERT INTO a361s_t SELECT i, i % 1000, i % 7, 'v' || i, i / 3.0 FROM generate_series(1, 30000) i;
ANALYZE a361s_t;
SET max_parallel_workers_per_gather = 0;
SET enable_sort = off;
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT k, a[1], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC LIMIT 12;
SELECT k, a[1], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k, a[1], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k LIMIT 12;
SELECT k, a[1], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k NULLS FIRST LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC NULLS LAST LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC;
EXPLAIN (COSTS OFF) SELECT k, j, a[1] FROM (SELECT k, j, array_agg(id) AS a FROM a361s_t GROUP BY 1, 2) g ORDER BY k, j DESC LIMIT 12;
SELECT k, j, a[1] FROM (SELECT k, j, array_agg(id) AS a FROM a361s_t GROUP BY 1, 2) g ORDER BY k, j DESC LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k, j, a[1] FROM (SELECT k, j, array_agg(id) AS a FROM a361s_t GROUP BY 1, 2) g ORDER BY k, j LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k FROM (SELECT DISTINCT k FROM a361s_t) g ORDER BY k DESC LIMIT 12;
EXPLAIN (COSTS OFF) SELECT k FROM (SELECT DISTINCT k FROM a361s_t) g ORDER BY k LIMIT 12;
-- Over an index on the key: the subquery's grouping reads it forward, whatever the query's ORDER BY; the
-- query's own grouping reads it backward for a descending one.
CREATE TABLE a361s_i (id int, k int, j int) WITH (autovacuum_enabled = off);
INSERT INTO a361s_i SELECT i, i % 1000, i % 7 FROM generate_series(1, 30000) i;
CREATE INDEX a361s_i_k ON a361s_i (k);
VACUUM ANALYZE a361s_i;
RESET enable_sort;
RESET work_mem;
SET enable_hashagg = off;
EXPLAIN SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k) g ORDER BY k DESC LIMIT 5;
SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k) g ORDER BY k DESC LIMIT 5;
EXPLAIN SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k) g ORDER BY k DESC;
EXPLAIN SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k) g ORDER BY k;
EXPLAIN SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k OFFSET 0) g ORDER BY k DESC;
EXPLAIN SELECT k, count(*) AS c FROM a361s_i GROUP BY k ORDER BY k DESC;
RESET enable_hashagg;
EXPLAIN SELECT k, c FROM (SELECT k, count(*) AS c FROM a361s_i GROUP BY k) g ORDER BY k DESC LIMIT 5;
DROP TABLE a361s_i;
SET enable_sort = off;
SET work_mem = '64kB';
-- The query's own grouping takes its ORDER BY's direction (transformGroupClause), as before.
EXPLAIN (COSTS OFF) SELECT k, (array_agg(id))[1] FROM a361s_t GROUP BY 1 ORDER BY k DESC LIMIT 12;
SELECT k, (array_agg(id))[1] FROM a361s_t GROUP BY 1 ORDER BY k DESC LIMIT 12;
RESET enable_sort;
EXPLAIN (COSTS OFF) SELECT k, a[1], md5(a::text) FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC LIMIT 12;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC LIMIT 12;
RESET work_mem;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC LIMIT 12;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k LIMIT 12;
-- (2) The Subquery Scan's Filter.
SET enable_sort = off;
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT k, length(s), md5(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k;
SELECT k, length(s), md5(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k;
EXPLAIN (COSTS OFF) SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k DESC;
EXPLAIN (COSTS OFF) SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0;
EXPLAIN (COSTS OFF) SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 AND length(s) > 100 ORDER BY k LIMIT 3;
-- (Its quals in the order a scan checks its own: an equivalence class's equality after the others of its cost.)
EXPLAIN (COSTS OFF) SELECT k, s FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 AND s > 'a';
EXPLAIN (COSTS OFF) SELECT k, s FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE s > 'a' AND k % 97 = 0 AND k > 3 AND md5(s) > 'a';
SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 AND length(s) > 100 ORDER BY k LIMIT 3;
RESET enable_sort;
RESET work_mem;
EXPLAIN SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k;
EXPLAIN SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k DESC;
SELECT k, length(s) FROM (SELECT k, string_agg(t, ',') AS s FROM a361s_t GROUP BY 1 OFFSET 0) g WHERE k % 97 = 0 ORDER BY k DESC;
-- (3) Read as it is: charged nothing; in another order, in part, or under a qual: cpu_tuple_cost a row.
EXPLAIN SELECT k + 1 FROM (SELECT k FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k + 1, j FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT j, k + 1 FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k + 1 FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k + j, k FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k, 1 FROM (SELECT k FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k, (SELECT 1) FROM (SELECT k FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k, j, k FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k::bigint, j FROM (SELECT k, j FROM a361s_t OFFSET 0) g;
EXPLAIN SELECT k, j FROM (SELECT k, j FROM a361s_t OFFSET 0) g ORDER BY j + 1;
-- A value a pulled-up subquery under an outer join computes at the scan (a PlaceHolderVar): charged. (A set
-- operation's coerced arm too: golden a285_plans.)
EXPLAIN SELECT * FROM (SELECT 1 AS one) a LEFT JOIN (SELECT k, 2 AS two FROM (SELECT k FROM a361s_t OFFSET 0) g) b ON true;
EXPLAIN SELECT k + 1, j FROM (SELECT k, j FROM a361s_t OFFSET 0) g WHERE j > 2;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g;
EXPLAIN SELECT a[1], k FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC;
EXPLAIN SELECT a[1], k FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC;
EXPLAIN SELECT a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g ORDER BY k DESC;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1) g WHERE k > 5;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1 ORDER BY 1) g;
EXPLAIN SELECT k, a[1] FROM (SELECT k, array_agg(id) AS a FROM a361s_t GROUP BY 1 ORDER BY max(j), 1) g;
EXPLAIN SELECT k + 1, r FROM (SELECT k, row_number() OVER (ORDER BY id) AS r FROM a361s_t) g;
DROP TABLE a361s_t;
