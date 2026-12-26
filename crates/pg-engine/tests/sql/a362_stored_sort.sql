-- A full sort over a sequential scan, by keys of few values: which of the rows of one key
-- comes first is PostgreSQL's sort's doing (its quicksort in memory; through runs, where
-- each run ends, which follows every tuple's counted length: strings on both sides of a
-- one-byte header's 126 bytes, numerics of one to five digits, NULLs). The engine holds
-- such a sort's rows as they are stored (agent 362's round 45) and must count them alike.
CREATE TABLE a362_ss (id int, k int, g int8, d date, f float8, n numeric, t text) WITH (autovacuum_enabled = off);
INSERT INTO a362_ss SELECT i, CASE WHEN i % 17 = 0 THEN NULL ELSE i * 7919 % 13 END, i % 5 - 2, date '2020-01-01' + i % 7,
  CASE WHEN i % 31 = 0 THEN 'NaN' WHEN i % 29 = 0 THEN NULL ELSE (i % 4) / 2.0 - 0.5 END,
  CASE WHEN i % 23 = 0 THEN NULL ELSE (i % 1000) * 123.456 END, left(repeat('ab', 70), i % 140)
  FROM generate_series(1, 60000) i;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k DESC NULLS LAST, g OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY g, d DESC OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY f DESC, g OFFSET 59985) x;
SELECT * FROM a362_ss ORDER BY d, k NULLS FIRST OFFSET 59997;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY g DESC, d OFFSET 0) x;
SET work_mem = '1MB';
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k DESC NULLS LAST, g OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY g, d DESC OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY f DESC, g OFFSET 59985) x;
SELECT * FROM a362_ss ORDER BY d, k NULLS FIRST OFFSET 59997;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY g DESC, d OFFSET 0) x;
SET work_mem = '64MB';
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY k DESC NULLS LAST, g OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY g, d DESC OFFSET 59985) x;
SELECT id, k, g, d, f, n, length(t) FROM (SELECT * FROM a362_ss ORDER BY f DESC, g OFFSET 59985) x;
SELECT * FROM a362_ss ORDER BY d, k NULLS FIRST OFFSET 59997;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY k OFFSET 0) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY g DESC, d OFFSET 0) x;
-- (A column added and one dropped: rows of two widths under one sort.)
ALTER TABLE a362_ss ADD COLUMN z int DEFAULT 3;
INSERT INTO a362_ss SELECT i, i % 13, i % 5 - 2, date '2020-01-01' + i % 7, 0.5, 1.5, 'late', i % 3 FROM generate_series(60001, 60400) i;
SET work_mem = '64kB';
SELECT id, k, g, d, f, n, length(t), z FROM (SELECT * FROM a362_ss ORDER BY z, k OFFSET 60385) x;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY k, z DESC OFFSET 0) x;
ALTER TABLE a362_ss DROP COLUMN f;
SELECT md5(string_agg(x::text, ',')) FROM (SELECT * FROM a362_ss ORDER BY g, z OFFSET 0) x;
RESET work_mem;
RESET max_parallel_workers_per_gather;
DROP TABLE a362_ss;
