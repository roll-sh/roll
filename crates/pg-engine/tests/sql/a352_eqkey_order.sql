-- Rows with equal index keys come out in PostgreSQL 18.6's order after updates: index-entry (HOT
-- chain root) TID order for a nested loop's inner index scan, with seq scans on and off (a plain
-- run executes the nested loop EXPLAIN shows since cand/a361-12; before it, a hash join ran).
-- 360's setup (UPDATEs before the index: some HOT, some moved), then HOT UPDATEs after the index
-- into the room a VACUUM left. string_agg(id) and stddev(f) read the rows in their order.
CREATE TABLE a352o_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a352o_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31) FROM generate_series(1, 20000) i;
UPDATE a352o_n SET v = NULL WHERE id % 53 = 0;
UPDATE a352o_n SET t = NULL WHERE id % 61 = 0;
CREATE INDEX a352o_n_g ON a352o_n (g);
VACUUM a352o_n;
UPDATE a352o_n SET f = f + 0.5 WHERE id % 89 = 5;
CREATE TABLE a352o_m (g int PRIMARY KEY, region int) WITH (autovacuum_enabled = off);
INSERT INTO a352o_m SELECT i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a352o_n;
VACUUM ANALYZE a352o_m;
SELECT pg_stat_force_next_flush();
SELECT n_tup_upd, n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = 'a352o_n';
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352o_n n JOIN a352o_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352o_n n JOIN a352o_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352o_n n JOIN a352o_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352o_n n JOIN a352o_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
