-- cost_agg charges a plain aggregate's final cost before its one row (agent 361): the startup cost of a
-- Partial Aggregate holds its states' serialization and that of a Finalize Aggregate its final functions; the
-- total is the startup and one cpu_tuple_cost. With aggregates whose serialization or final function costs
-- more than the rounding hides (numeric sums and averages, var_pop, stddev), the startup was 0.01 low.
CREATE TABLE a361g_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text, d date) WITH (autovacuum_enabled = off);
INSERT INTO a361g_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31), date '2020-01-01' + (i % 400) FROM generate_series(1, 20000) i;
CREATE INDEX a361g_n_g ON a361g_n (g);
VACUUM ANALYZE a361g_n;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN SELECT sum(n.v) FROM a361g_n n;
EXPLAIN SELECT sum(n.v), sum(n.v + 1) FROM a361g_n n;
EXPLAIN SELECT avg(n.f), var_pop(n.f) FROM a361g_n n;
EXPLAIN SELECT avg(n.f), var_pop(n.f), avg(n.id), sum(n.v) FROM a361g_n n;
EXPLAIN SELECT sum(n.v), sum(n.v + 1), sum(n.v + 2), sum(n.v + 3) FROM a361g_n n;
EXPLAIN SELECT count(*), max(n.t), min(n.d) FROM a361g_n n;
EXPLAIN SELECT avg(n.v), stddev(n.v), sum(n.id), avg(n.id) FROM a361g_n n WHERE n.g < 50;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;
DROP TABLE a361g_n;
