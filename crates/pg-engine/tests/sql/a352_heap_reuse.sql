-- Where updated rows land, as in PostgreSQL 18.6: HOT updates into line pointers a VACUUM
-- freed, rows moved to the pages the free space map offers, and pages pruned by an index
-- insert's unique check (_bt_check_unique fetches the key's old versions from the heap, and
-- heap_page_prune_opt prunes their page first, freeing it for the next moved row). a352r_n
-- runs the statements with no read between them: a read prunes the pages it reads, which
-- would hide that prune (row 15847's non-HOT update prunes page 148, where 10919 and 10980
-- then go). a352r_s runs them with the ctids read after each statement (one digest, in id
-- order). Then the equal keys' order through a nested loop's inner index scan, which follows
-- the TIDs.

CREATE TABLE a352r_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a352r_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31) FROM generate_series(1, 20000) i;
UPDATE a352r_n SET v = NULL WHERE id % 53 = 0;
UPDATE a352r_n SET t = NULL WHERE id % 61 = 0;
CREATE INDEX a352r_n_g ON a352r_n (g);
VACUUM a352r_n;
UPDATE a352r_n SET f = f + 0.5 WHERE id % 89 = 5;
UPDATE a352r_n SET f = f + 0.25 WHERE id % 89 = 5;
UPDATE a352r_n SET t = 'x' WHERE id % 89 = 5 OR id % 61 = 0;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_n;
SELECT id, ctid FROM a352r_n WHERE id IN (10919, 10980, 11102, 15847) ORDER BY id;
VACUUM ANALYZE a352r_n;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_n;
CREATE TABLE a352r_s (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text) WITH (autovacuum_enabled = off);
INSERT INTO a352r_s SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31) FROM generate_series(1, 20000) i;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
UPDATE a352r_s SET v = NULL WHERE id % 53 = 0;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
UPDATE a352r_s SET t = NULL WHERE id % 61 = 0;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
CREATE INDEX a352r_s_g ON a352r_s (g);
VACUUM a352r_s;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
UPDATE a352r_s SET f = f + 0.5 WHERE id % 89 = 5;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
UPDATE a352r_s SET f = f + 0.25 WHERE id % 89 = 5;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
UPDATE a352r_s SET t = 'x' WHERE id % 89 = 5 OR id % 61 = 0;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a352r_s;
CREATE TABLE a352r_m (g int PRIMARY KEY, region int) WITH (autovacuum_enabled = off);
INSERT INTO a352r_m SELECT i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a352r_m;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352r_n n JOIN a352r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
SELECT n.g, md5(string_agg(n.id::text, ',')), stddev(n.f) FROM a352r_n n JOIN a352r_m m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g;
