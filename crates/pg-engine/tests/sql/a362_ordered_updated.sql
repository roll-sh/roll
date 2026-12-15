-- A table past the model's size (over 400,000 row versions) read by aggregations that see
-- their rows' order, before and after UPDATEs put rows out of key order: a hashed grouping's
-- groups in the order its table gives them, float sums in the order the rows are added.
-- (Autovacuum off: a vacuum between two of these statements frees room the next one's rows
-- take, and PostgreSQL's own sums differ then. A VACUUM put before the INSERT below changes
-- the sum after it, and one recording of this file had another last sum than every other.)
CREATE TABLE a362_ou (id int, k int, n int, f float8) WITH (autovacuum_enabled = off);
INSERT INTO a362_ou SELECT i, CASE WHEN i <= 9000 THEN i * 7 % 9000 ELSE i % 9000 END, i % 1000,
  CASE WHEN i % 3 = 0 THEN 0.1 * i ELSE 1e-3 / i END FROM generate_series(1, 420000) i;
ANALYZE a362_ou;
SET max_parallel_workers_per_gather = 0;
SELECT sum(f), avg(f), count(*) FROM a362_ou;
SELECT md5(string_agg(k::text || ':' || c::text, ',')) FROM (SELECT k, count(*) AS c FROM a362_ou GROUP BY k) g;
SELECT k, c, s FROM (SELECT k, count(*) AS c, sum(n) AS s FROM a362_ou GROUP BY k) g LIMIT 12;
UPDATE a362_ou SET n = n + 5000, f = 1e17 WHERE id % 12007 = 5;
UPDATE a362_ou SET n = n + 1 WHERE id BETWEEN 2 AND 40;
DELETE FROM a362_ou WHERE id % 99991 = 0;
SELECT sum(f), avg(f), count(*) FROM a362_ou;
SELECT sum(f) FROM a362_ou WHERE n < 500;
SELECT max(f), min(f), sum(n) FROM a362_ou;
SELECT md5(string_agg(k::text || ':' || c::text, ',')) FROM (SELECT k, count(*) AS c FROM a362_ou GROUP BY k) g;
SELECT md5(string_agg(n::text || ':' || s::text, ',')) FROM (SELECT n, sum(f) AS s FROM a362_ou GROUP BY n) g;
SELECT k, c, s FROM (SELECT k, count(*) AS c, sum(n) AS s FROM a362_ou GROUP BY k) g LIMIT 12;
SELECT k, x, y FROM (SELECT k, max(n) AS x, min(id) AS y FROM a362_ou GROUP BY k) g LIMIT 12;
-- (more rows, and more out of place)
INSERT INTO a362_ou SELECT i, i % 9000, i % 1000, 0.5 FROM generate_series(420001, 421000) i;
UPDATE a362_ou SET f = -1e17, n = 7 WHERE id % 20011 = 11;
SELECT sum(f), avg(f), count(*) FROM a362_ou;
SELECT md5(string_agg(k::text || ':' || c::text, ',')) FROM (SELECT k, count(*) AS c FROM a362_ou GROUP BY k) g;
SELECT md5(string_agg(n::text || ':' || s::text, ',')) FROM (SELECT n, sum(f) AS s FROM a362_ou GROUP BY n) g;
-- (one row in ten out of place: too many for the chunks, the heap-order stream's rows; the
-- float sum was 1.200000002939596e+18 here until an UPDATE's own scan read in heap order,
-- cand/a351-46)
UPDATE a362_ou SET n = n + 1 WHERE id % 10 = 3;
SELECT count(*), sum(n) FROM a362_ou;
SELECT sum(f), avg(f), count(*) FROM a362_ou;
SELECT md5(string_agg(n::text || ':' || s::text, ',')) FROM (SELECT n, sum(f) AS s FROM a362_ou GROUP BY n) g;
SELECT md5(string_agg(k::text || ':' || c::text, ',')) FROM (SELECT k, count(*) AS c FROM a362_ou GROUP BY k) g;
RESET max_parallel_workers_per_gather;
DROP TABLE a362_ou;
