-- Agent 362: min / max over strings, which a scan's row path now compares where they are
-- stored (a value is made only of one that changes the best). The same results as
-- PostgreSQL 18.6: plain and grouped, filtered, with NULLs, beside sums and counts, text
-- and varchar by bytes, bpchar by its rule (compared without trailing spaces, the first of
-- equal values kept), a column under a collation that doesn't sort by bytes.
CREATE COLLATION a362_mm_ci (provider = icu, locale = '@colStrength=secondary', deterministic = false);
CREATE TABLE a362_mm (id int, k int, t text, v varchar(20), b bpchar, u text COLLATE "en-x-icu", w text COLLATE a362_mm_ci, n int, f float8);
INSERT INTO a362_mm
  SELECT i, i % 97,
         CASE WHEN i % 23 = 0 THEN NULL ELSE 'v' || (i * 7919 % 1000) END,
         (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', ''])[1 + i % 8] || (i % 3),
         CASE WHEN i = 3 THEN 'zz' || chr(9) ELSE (ARRAY['ab', 'ab ', 'AB', 'b', 'a', 'zz ', 'zz'])[1 + (i * 5) % 7] END,
         (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', 'B'])[1 + (i * 3) % 8],
         (ARRAY['abc', 'ABC', 'Abc', 'def', 'DEF', 'b', 'B'])[1 + (i * 5) % 7],
         i % 1000, i / 7.0
  FROM generate_series(1, 30000) i;
ANALYZE a362_mm;
-- one aggregate, then beside others (the three of a wide scan: a sum, a count, a max)
SELECT max(t), min(t) FROM a362_mm;
SELECT sum(n), count(f), max(t) FROM a362_mm;
SELECT min(v), max(v), count(*), sum(n), min(t), max(t), count(t) FROM a362_mm;
-- bpchar: without trailing spaces, the first of equal values kept; shown by its bytes. One
-- row's value, the third's, ends in a tab, which sorts below the space trimmed off the
-- first row's: in that row alone, so the part of the scan that reads it has seen 'zz '
-- before it (a part that met it first would have it right by its first value).
SELECT encode(convert_to(max(b)::text, 'UTF8'), 'hex'), octet_length(max(b)), min(b), octet_length(min(b)) FROM a362_mm;
SELECT encode(convert_to(max(b)::text, 'UTF8'), 'hex'), min(b) FROM a362_mm WHERE id > 3;
SELECT max(b), octet_length(max(b)), min(b) FROM a362_mm WHERE b NOT LIKE '%' || chr(9);
SELECT max(b), min(b) FROM a362_mm WHERE b NOT LIKE '%' || chr(9) AND id > 3;
SELECT k % 5 AS g, encode(convert_to(max(b)::text, 'UTF8'), 'hex'), min(b), octet_length(max(b)::text), max(v), min(t) FROM a362_mm GROUP BY 1 ORDER BY 1;
-- under collations that don't sort by bytes
SELECT max(u), min(u), max(w), min(w) FROM a362_mm;
SELECT k % 4 AS g, max(u), min(u), min(w), max(w) FROM a362_mm GROUP BY 1 ORDER BY 1;
SELECT max(u COLLATE "C"), min(u COLLATE "C"), max(t COLLATE "en-x-icu"), min(v COLLATE "en-x-icu") FROM a362_mm;
-- filtered, grouped, NULLs only
SELECT max(t), min(t), count(*) FROM a362_mm WHERE n < 100;
SELECT max(t), min(t), count(*) FROM a362_mm WHERE f > 2000 AND v LIKE 'a%';
-- (strings that differ in their last byte alone, the largest coming last: rows 1, 9, 17
-- hold Banana1, Banana0, Banana2; rows 10, 18, 26 cherry1, cherry0, cherry2)
SELECT max(v), min(v), count(*) FROM a362_mm WHERE id <= 20 AND v LIKE 'Banana%';
SELECT max(v), min(v), count(*) FROM a362_mm WHERE id BETWEEN 3 AND 30 AND v LIKE 'cherry%';
SELECT max(t), min(t), count(*) FROM a362_mm WHERE id % 23 = 0;
SELECT max(t), min(v) FROM a362_mm WHERE id < 0;
SELECT k, max(t), min(t), min(v), max(v), sum(n) FROM a362_mm GROUP BY k ORDER BY k LIMIT 12;
SELECT count(*), md5(string_agg(k::text || max_t || min_v, ',' ORDER BY k)) FROM (SELECT k, max(t) AS max_t, min(v) AS min_v FROM a362_mm GROUP BY k) g;
SELECT k % 3 AS g, max(t) FILTER (WHERE n > 500), min(v) FILTER (WHERE id % 2 = 0), max(t || 'x'), min(upper(v)) FROM a362_mm GROUP BY 1 ORDER BY 1;
-- after updates, deletes and rows put in freed space
UPDATE a362_mm SET t = 'zzz' || id, b = 'zz  ' WHERE id % 1000 = 7;
DELETE FROM a362_mm WHERE t = 'v999' OR v = 'a0';
SELECT max(t), min(t), max(v), min(v), max(b), octet_length(max(b)), count(*) FROM a362_mm;
-- columns added after the rows were stored (a default, none), then one dropped between
-- two that are read: count's NULL test and min / max where the rows are stored
ALTER TABLE a362_mm ADD COLUMN z text DEFAULT 'zdef';
ALTER TABLE a362_mm ADD COLUMN y text;
UPDATE a362_mm SET z = 'zz' || id, y = 'y' || (id % 50) WHERE id % 500 = 3;
UPDATE a362_mm SET z = NULL WHERE id % 500 = 4;
SELECT count(*), count(z), max(z), min(z), count(y), max(y), min(y), count(t), count(v) FROM a362_mm;
SELECT k % 4 AS g, count(z), max(z), min(z), count(y), max(y), min(y) FROM a362_mm GROUP BY 1 ORDER BY 1;
ALTER TABLE a362_mm DROP COLUMN v;
SELECT count(*), count(t), max(t), min(t), count(b), max(b), min(b), count(u), max(u COLLATE "C"), count(z), max(z), count(y), min(y), count(n), count(f) FROM a362_mm;
SELECT k % 4 AS g, count(t), max(t), count(b), max(b), count(z), min(z), count(y), count(n) FROM a362_mm GROUP BY 1 ORDER BY 1;
SELECT count(t), max(t), count(z), max(z) FROM a362_mm WHERE n > 900;
DROP TABLE a362_mm;
DROP COLLATION a362_mm_ci;
