-- Agent 362: min / max over a table rows of which were updated and deleted since they were
-- loaded, read by a serial plan (workers off): the same as PostgreSQL 18.6 for the types
-- whose equal values are identical (integers, dates, timestamps, booleans, strings), where
-- the rows' order can't show, and for those where it can (a float's 0 and -0, a numeric's
-- 1.0 and 1.00, a bpchar's trailing spaces: the first or the last of equal values, by the
-- heap's order), plain, grouped and filtered.
CREATE TABLE a362_mu2 (id int, n int, big int8, d date, ts timestamp, ok bool, t text, v varchar(12), f float8, x numeric, c bpchar);
INSERT INTO a362_mu2
  SELECT i, i % 1000, i::int8 * 1000003, date '2024-01-01' + i % 400, timestamp '2024-01-01' + (i % 5000) * interval '1 minute',
         i % 3 = 0, 'k' || (i * 7919 % 9973), 'v' || (i % 50),
         CASE WHEN i % 500 = 0 THEN float8 '-0' WHEN i % 499 = 0 THEN float8 '0' ELSE i / 7.0 END,
         CASE i % 4 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE (i % 90)::numeric END,
         CASE i % 3 WHEN 0 THEN 'ab' WHEN 1 THEN 'ab  ' ELSE 'zz' END
  FROM generate_series(1, 30000) i;
ANALYZE a362_mu2;
SET max_parallel_workers_per_gather = 0;
SELECT max(n), min(n), max(big), min(big), max(d), min(d), max(ts), min(ts) FROM a362_mu2;
UPDATE a362_mu2 SET n = n + 5000, t = 'zzz' || id WHERE id % 3001 = 0;
UPDATE a362_mu2 SET f = CASE WHEN id % 2 = 0 THEN float8 '-0' ELSE float8 '0' END, x = 1.000 WHERE id % 2003 = 0 AND id < 28000;
-- (the first row moved: the first of the bpchar values equal to 'ab' is another row's now)
UPDATE a362_mu2 SET n = n WHERE id = 1;
DELETE FROM a362_mu2 WHERE id % 997 = 0;
SELECT max(n), min(n) FROM a362_mu2;
SELECT max(t), min(t), max(v), min(v) FROM a362_mu2;
SELECT max(d), min(d), max(ts), min(ts), max(big), min(big), bool_and(ok), max(ok::int) FROM a362_mu2;
SELECT sum(n), count(t), max(t), min(n) FROM a362_mu2;
SELECT max(n), min(t), count(*) FROM a362_mu2 WHERE n < 100;
SELECT ok, max(n), min(t), max(d), min(ts) FROM a362_mu2 GROUP BY ok ORDER BY ok;
SELECT v, max(n), min(t) FROM a362_mu2 GROUP BY v ORDER BY v LIMIT 8;
-- (a grouping sorted on its key)
SET enable_hashagg = off;
SELECT n, max(id), min(d), count(*) FROM a362_mu2 GROUP BY n ORDER BY n DESC LIMIT 6;
RESET enable_hashagg;
-- (equal values that differ: which is kept)
SELECT max(f), min(f) FROM a362_mu2 WHERE f BETWEEN -1 AND 1;
SELECT min(x), max(x) FROM a362_mu2 WHERE x <= 1;
SELECT max(c), min(c), octet_length(max(c)), octet_length(min(c)) FROM a362_mu2;
SELECT max(n), min(f), min(x) FROM a362_mu2 WHERE f BETWEEN -1 AND 1 AND x <= 1;
VACUUM a362_mu2;
INSERT INTO a362_mu2 SELECT i, i % 7, i, date '2025-06-01', timestamp '2025-06-01', true, 'new' || i, 'w', 0, 1.0000, 'ab ' FROM generate_series(30001, 30400) i;
SELECT max(n), min(n), max(t), min(t), max(d), max(ts), min(v) FROM a362_mu2;
SELECT min(x), max(c), octet_length(max(c)), min(f) FROM a362_mu2 WHERE x <= 1 AND f BETWEEN -1 AND 1;
RESET max_parallel_workers_per_gather;
SELECT max(n), min(t), max(v), min(d) FROM a362_mu2;
DROP TABLE a362_mu2;
