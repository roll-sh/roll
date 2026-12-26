-- Aggregates over a scan's batch that read the rows' values and no key (agent 352): a row block's
-- rows go to the batch without their keys, a value stored out of line (TOAST) with its key, as
-- its columns are fetched by it. count(*) and sums of every column kind in parallel and serially,
-- after an UPDATE and a DELETE, and with a transaction's own writes in the range. The floats are
-- exact in binary, so their sums don't depend on the order rows are added in.
CREATE TABLE a352k_t (id int NOT NULL, a int NOT NULL, b text, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a352k_t SELECT g, g % 97, CASE WHEN g % 50 = 0 THEN (SELECT string_agg(md5(g::text || i::text), '') FROM generate_series(1, 100) i) ELSE 'b' || g END, (g % 1000) * 0.25 FROM generate_series(1, 60000) g;
VACUUM (ANALYZE) a352k_t;
SELECT count(*) FILTER (WHERE length(b) > 3000) AS toasted FROM a352k_t;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT count(*), sum(c) FROM a352k_t;
SELECT count(*), sum(c) FROM a352k_t;
SELECT sum(a), sum(c), avg(c), count(b), sum(length(b)) FROM a352k_t;
UPDATE a352k_t SET c = c + 0.5, b = b || 'u' WHERE id % 7 = 3;
DELETE FROM a352k_t WHERE id % 11 = 5;
SELECT count(*), sum(c) FROM a352k_t;
SELECT sum(a), sum(c), count(b), sum(length(b)) FROM a352k_t;
BEGIN;
DELETE FROM a352k_t WHERE id % 13 = 1;
UPDATE a352k_t SET c = c + 1 WHERE id % 17 = 2;
SELECT count(*), sum(c) FROM a352k_t;
ROLLBACK;
SELECT count(*), sum(c), sum(length(b)) FROM a352k_t;
SET max_parallel_workers_per_gather = 0;
SELECT count(*), sum(c), sum(a), sum(length(b)) FROM a352k_t;
