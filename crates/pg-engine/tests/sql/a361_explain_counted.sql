-- EXPLAIN ANALYZE's lines counted as PostgreSQL 18.6 counts them, second part (agent 361): the Sort
-- a grouped aggregate reads (a datum sort of one by-value column, a DISTINCT aggregate's rows, on disk
-- past work_mem); what a merge join has its inner side return (the rows ExecMergeJoin's walk asks
-- for: fewer when the join ends first or its parent stops reading it, more after a restore to the
-- mark) and what a Materialize under it keeps (trimmed at the mark); a HashAggregate's memory (the
-- table's meta context with its expression context and the bucket arrays it grew out of, each
-- min / max value of a by-reference type copied as it is kept) and where it starts spilling; the
-- rows a hash or merge join's filter removed; an ungrouped aggregate nothing reads, which is a
-- Result that reads no table.
CREATE TABLE a361n_f (id int NOT NULL, k int, v text) WITH (autovacuum_enabled = off);
INSERT INTO a361n_f SELECT i, i % 7000, md5((i * 3)::text) FROM generate_series(1, 21000) i;
INSERT INTO a361n_f SELECT 500000 + i, 77, 'hot ' || i FROM generate_series(1, 250) i;
CREATE INDEX a361n_f_k ON a361n_f (k);
CREATE TABLE a361n_o (k int, g int);
INSERT INTO a361n_o SELECT i, i % 7 FROM generate_series(1, 400) i;
INSERT INTO a361n_o VALUES (NULL, 1), (6999, 2), (7000, 3), (900000, 4);
CREATE TABLE a361n_x (id int, w int);
INSERT INTO a361n_x SELECT i * 3, i FROM generate_series(1, 3000) i;
CREATE TABLE a361n_b (id int PRIMARY KEY, a int, d int);
INSERT INTO a361n_b SELECT i, i % 2000 + 1, i % 5000 FROM generate_series(1, 20000) i;
CREATE INDEX a361n_b_a ON a361n_b (a);
CREATE TABLE a361n_c (id int, e int);
INSERT INTO a361n_c SELECT i, i % 40 FROM generate_series(1, 300) i;
CREATE TABLE a361n_d (id int, f int);
INSERT INTO a361n_d SELECT i, i % 7 FROM generate_series(1, 5000) i;
CREATE TABLE a361n_e (id int, g int);
INSERT INTO a361n_e SELECT i, i % 3 FROM generate_series(1, 40) i;
CREATE TABLE a361n_h AS SELECT i AS id, i % 3 AS g3, i % 100 AS g100, i % 230 AS g230, i % 400 AS g400, i % 900 AS g900,
    md5((i % 300)::text) AS t300 FROM generate_series(1, 20000) i;
VACUUM ANALYZE a361n_f;
VACUUM ANALYZE a361n_b;
VACUUM ANALYZE a361n_h;
ANALYZE a361n_o;
ANALYZE a361n_x;
ANALYZE a361n_c;
ANALYZE a361n_d;
ANALYZE a361n_e;
SET max_parallel_workers_per_gather = 0;

-- a HashAggregate's by-reference values past a chunk: each in a 2 kB chunk; past 8 kB a block each
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g100, max(repeat(t300, 40)) FROM a361n_h WHERE g100 < 20 GROUP BY g100;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g100, max(repeat(t300, 300)), min(rpad(t300, 6400, 'x')) FROM a361n_h WHERE g100 < 20 GROUP BY g100;

-- a grouped aggregate's Sort: a datum sort of one int4 column; a DISTINCT aggregate's rows
SET enable_hashagg = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT d, count(*) FROM a361n_b GROUP BY d;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT f, count(DISTINCT id) FROM a361n_d GROUP BY f;
RESET enable_hashagg;

-- merge joins: the inner Sort returns the rows the join asked for (it ends at the outer side's last
-- key; rows are read again after a restore), under another merge join that stops reading it too
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_e e JOIN a361n_d d ON d.id = e.id JOIN a361n_b b ON b.d = d.id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_x x JOIN (a361n_o o JOIN a361n_f f ON f.k = o.k) ON f.k = x.id % 400;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_o o LEFT JOIN a361n_d d ON d.id = o.k;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_e e WHERE EXISTS (SELECT 1 FROM a361n_d d WHERE d.f = e.id);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_e e WHERE NOT EXISTS (SELECT 1 FROM a361n_d d WHERE d.f = e.id);
-- a LIMIT stops the join: its inputs returned what it read till then
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT d.id, b.id FROM a361n_d d JOIN a361n_b b ON b.d = d.id ORDER BY d.id LIMIT 25;
-- the rows a merge join's filter removed
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_d d JOIN a361n_b b ON b.d = d.id AND b.a > d.f * 300;
RESET enable_hashjoin;
RESET enable_nestloop;

-- a Materialize under a merge join keeps the rows from the mark on
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_x x JOIN a361n_f f ON f.k = x.w;
-- a grouped aggregate's Sort on disk
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT v, count(*) FROM a361n_f GROUP BY v;
-- a HashAggregate past hash_mem: where it starts spilling, its peak with the partitions' buffers
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT d, count(*) FROM a361n_b GROUP BY d;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT a, count(*) FROM a361n_b GROUP BY a;
-- with its HAVING folded into the node (the node's rows are the filter's): the aggregation's own figures
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT d, count(*) FROM a361n_b GROUP BY d HAVING min(id) > 2500;
-- one max(text) is planned to spill: its state's width and palloc overhead (get_agg_clause_costs)
EXPLAIN SELECT g900, max(t300) FROM a361n_h GROUP BY g900;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g900, max(t300) FROM a361n_h GROUP BY g900;
SET hash_mem_multiplier = 1.5;
EXPLAIN SELECT g900, avg(id) FROM a361n_h GROUP BY g900;
EXPLAIN SELECT g900, max(id::numeric) FROM a361n_h GROUP BY g900;
RESET hash_mem_multiplier;
RESET work_mem;

-- a HashAggregate in memory: the bucket array's block (grown by a lookup of a group already there;
-- 512 buckets a 16 kB block; the arrays a table grew out of stay), two keys, the values min and max
-- keep
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g230, count(*) FROM a361n_h GROUP BY g230;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g400, count(*) FROM a361n_h GROUP BY g400;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g400, max(t300) FROM a361n_h GROUP BY g400 HAVING min(id) > 200;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g, count(*) FROM generate_series(1, 5000) g GROUP BY g;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g100, (g3 > 0), count(*) FROM a361n_h GROUP BY 1, 2;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT DISTINCT g230 FROM a361n_h;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT k, max(v), min(v) FROM a361n_f GROUP BY k;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT t300, count(*), max(t300), min(t300) FROM a361n_h GROUP BY t300;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT g400, max(t300), min(t300), max(id::text), min(g900::numeric), max(g900::numeric / 7) FROM a361n_h GROUP BY g400;

-- the rows a hash join's filter removed (an inner join, a semi join)
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_o o JOIN a361n_f f ON f.k = o.k AND f.id > o.g;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_o o WHERE EXISTS (SELECT 1 FROM a361n_f f WHERE f.k = o.k AND f.id > o.g * 3000);

-- an ungrouped aggregate nothing reads over one table: a Result, the table never read
EXPLAIN SELECT 1 FROM (SELECT count(*) FROM a361n_c WHERE e > 5) s;
EXPLAIN (COSTS OFF) SELECT b.id FROM a361n_b b, (SELECT count(*) AS n FROM a361n_c) s WHERE b.id < 5;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361n_b b, (SELECT count(*) AS n FROM a361n_c) s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT (SELECT 1 FROM (SELECT count(*) FROM a361n_c c WHERE c.e = b.a) s) FROM a361n_b b WHERE b.id < 4;
SELECT b.id, s.x FROM a361n_b b, (SELECT 7 AS x, count(*) AS n FROM a361n_c WHERE e < 0) s WHERE b.id < 3 ORDER BY 1;
-- read, or over a join: still aggregated
EXPLAIN (COSTS OFF) SELECT s.m FROM (SELECT count(*) AS n, max(e) AS m FROM a361n_c) s;
EXPLAIN (COSTS OFF) SELECT 1 FROM (SELECT count(*) FROM a361n_c c JOIN a361n_e e ON e.id = c.e) s;
-- TPC-H q11's shape at the default work_mem: 30,517 groups of sum(numeric * int) past hash_mem (five batches),
-- its HAVING over an InitPlan folded into the node
CREATE TABLE a361n_ps (pk int NOT NULL, sk int NOT NULL, qty int, cost numeric(15,2));
INSERT INTO a361n_ps SELECT ((i::bigint * 7919) % 30517 + 1)::int, i % 405, ((i::bigint * 31) % 9999 + 1)::int,
    ((i::bigint * 104729) % 99901 + 100)::numeric / 100 FROM generate_series(1, 32400) i;
ANALYZE a361n_ps;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT pk, sum(cost * qty) AS value FROM a361n_ps GROUP BY pk
HAVING sum(cost * qty) > (SELECT sum(cost * qty) * 0.0001 FROM a361n_ps) ORDER BY value DESC;
-- a hash right anti join's filter counted on hashed rows matched before too (ExecHashJoin tries them again)
SET enable_mergejoin = off;
SET enable_nestloop = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_x x WHERE NOT EXISTS (SELECT 1 FROM a361n_b b WHERE b.a = x.w AND b.d > x.id);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_e e WHERE NOT EXISTS (SELECT 1 FROM a361n_b b WHERE b.d = e.id AND b.a % 3 <> e.g);
RESET enable_mergejoin;
RESET enable_nestloop;
-- merge joins with a join filter: the inner side returns what the walk asks of it, the pairs the
-- filter rejects passed over (inner, left, semi and anti joins, a join of a table with itself, under a LIMIT)
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_c c JOIN a361n_b b ON b.a = c.e AND b.d <> c.id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_c c LEFT JOIN a361n_b b ON b.a = c.e AND b.d <> c.id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_c c WHERE EXISTS (SELECT 1 FROM a361n_b b WHERE b.a = c.e AND b.d <> c.id);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_c c WHERE NOT EXISTS (SELECT 1 FROM a361n_b b WHERE b.a = c.e AND b.d <> c.id);
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_c c JOIN a361n_c c2 ON c2.e = c.e AND c2.id < c.id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT * FROM a361n_c c JOIN a361n_b b ON b.a = c.e AND b.d <> c.id LIMIT 7;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT count(*) FROM a361n_x x JOIN a361n_b b ON b.id = x.id AND b.d > x.w;
RESET enable_hashjoin;
RESET enable_nestloop;
DROP TABLE a361n_f, a361n_o, a361n_x, a361n_b, a361n_c, a361n_d, a361n_e, a361n_h, a361n_ps;
