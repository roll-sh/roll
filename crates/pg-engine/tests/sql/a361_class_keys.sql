-- An equivalence class's first member, as the equality was written (agent 361).
-- cost_incremental_sort estimates a presorted key's groups from its class's first member, whichever member
-- the sort names: a join's `m.g = n.g` sizes them by m.g (what m's filter leaves), `n.g = m.g` by n.g.
-- prepare_sort_from_pathkeys sorts on the first target list entry found in the key's class:
-- `SELECT n.g ... ON m.g = n.g ORDER BY m.g` shows `Sort Key: n.g`. Not across types (a class's member is
-- then the column cast), an outer join's ON clause or an expression's equality.
CREATE TABLE a361k_n (id int PRIMARY KEY, g int NOT NULL, v numeric(12,2), f float8, t text, d date) WITH (autovacuum_enabled = off);
INSERT INTO a361k_n SELECT i, i % 97, (i * 7 % 1000) / 4.0, ((i * 13) % 1000) / 1000.0, 'r' || (i % 31), date '2020-01-01' + (i % 400) FROM generate_series(1, 20000) i;
CREATE INDEX a361k_n_g ON a361k_n (g);
VACUUM ANALYZE a361k_n;
CREATE TABLE a361k_m (g int PRIMARY KEY, name text, region int) WITH (autovacuum_enabled = off);
INSERT INTO a361k_m SELECT i, 'name' || i, i % 5 FROM generate_series(0, 96) i;
VACUUM ANALYZE a361k_m;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3 ORDER BY n.g, m.name;
EXPLAIN SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON n.g = m.g WHERE m.region < 3 ORDER BY n.g, m.name;
EXPLAIN SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3 ORDER BY m.g, m.name;
EXPLAIN SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON n.g = m.g WHERE m.region < 3 ORDER BY m.g, m.name;
EXPLAIN SELECT n.g, m.name FROM a361k_n n, a361k_m m WHERE m.region < 3 AND m.g = n.g ORDER BY n.g, m.name;
EXPLAIN SELECT n.g, m.name FROM a361k_n n, a361k_m m WHERE n.g = m.g AND m.region < 3 ORDER BY n.g, m.name;
EXPLAIN (COSTS OFF) SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g ORDER BY m.g, n.id;
EXPLAIN (COSTS OFF) SELECT m.name, n.g FROM a361k_n n JOIN a361k_m m ON m.g = n.g ORDER BY m.g DESC, n.id;
EXPLAIN (COSTS OFF) SELECT m.g, n.g FROM a361k_n n JOIN a361k_m m ON m.g = n.g ORDER BY n.g, n.id;
EXPLAIN (COSTS OFF) SELECT n.g, m.g FROM a361k_n n JOIN a361k_m m ON m.g = n.g ORDER BY m.g NULLS FIRST, n.id;
EXPLAIN (COSTS OFF) SELECT m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3 ORDER BY n.g, m.name;
EXPLAIN (COSTS OFF) SELECT m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3 ORDER BY m.g, m.name;
EXPLAIN (COSTS OFF) SELECT n.id, m.name FROM a361k_n n LEFT JOIN a361k_m m ON m.g = n.g ORDER BY m.g, n.id;
EXPLAIN (COSTS OFF) SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g + 1 ORDER BY m.g, n.id;
EXPLAIN (COSTS OFF) SELECT n.g, m.name, k.g FROM a361k_n n JOIN a361k_m m ON m.g = n.g JOIN a361k_m k ON k.g = m.g ORDER BY k.g, n.id;
SELECT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE n.id < 200 ORDER BY m.g DESC, n.id LIMIT 4;
SET enable_hashagg = off;
EXPLAIN SELECT DISTINCT n.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3;
EXPLAIN SELECT DISTINCT n.g, m.name FROM a361k_n n JOIN a361k_m m ON n.g = m.g WHERE m.region < 3;
EXPLAIN SELECT DISTINCT m.g, m.name FROM a361k_n n JOIN a361k_m m ON m.g = n.g WHERE m.region < 3;
RESET enable_hashagg;
RESET max_parallel_workers_per_gather;
DROP TABLE a361k_n, a361k_m;
