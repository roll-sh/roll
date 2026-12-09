-- min / max over a text or varchar column of a scan aggregated in batches (agent 362): by
-- the column's bytes only where that is its order. In a database whose default collation
-- doesn't sort by bytes the same statements must give the collation's min / max ('Zed', not
-- 'cherry'; 'a', not 'Apple'), beside sums and counts, grouped by a column, filtered; a
-- column COLLATE "C" there, and every column of a C database, by bytes.
CREATE DATABASE locale_mm_icu LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0;
CREATE DATABASE locale_mm_c TEMPLATE template0;
\c locale_mm_icu
CREATE TABLE t (id int, g int, s text, v varchar(10), c text COLLATE "C");
INSERT INTO t SELECT i, i % 5,
    CASE WHEN i % 29 = 0 THEN NULL ELSE (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', 'B'])[1 + i % 8] END,
    (ARRAY['b', 'A', 'a', 'B', 'Z', 'z', 'é', 'e'])[1 + (i * 3) % 8],
    (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', 'B'])[1 + i % 8]
  FROM generate_series(1, 30000) i;
ANALYZE t;
SELECT max(s), min(s), max(v), min(v) FROM t;
SELECT sum(id), count(s), max(s) FROM t;
SELECT g, max(s), min(s), max(v), min(v), count(*) FROM t GROUP BY g ORDER BY g;
SELECT max(s), min(v), count(*) FROM t WHERE id % 7 = 3;
SELECT max(c), min(c), max(s COLLATE "C"), min(s COLLATE "C") FROM t;
SELECT g, max(c), min(c), sum(id) FROM t GROUP BY g ORDER BY g;
\c locale_mm_c
CREATE TABLE t (id int, g int, s text, v varchar(10), u text COLLATE "en-x-icu");
INSERT INTO t SELECT i, i % 5,
    CASE WHEN i % 29 = 0 THEN NULL ELSE (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', 'B'])[1 + i % 8] END,
    (ARRAY['b', 'A', 'a', 'B', 'Z', 'z', 'é', 'e'])[1 + (i * 3) % 8],
    (ARRAY['apple', 'Banana', 'cherry', 'Apple', 'banana', 'Zed', 'a', 'B'])[1 + i % 8]
  FROM generate_series(1, 30000) i;
ANALYZE t;
SELECT max(s), min(s), max(v), min(v) FROM t;
SELECT sum(id), count(s), max(s) FROM t;
SELECT g, max(s), min(s), max(v), min(v), count(*) FROM t GROUP BY g ORDER BY g;
SELECT max(s), min(v), count(*) FROM t WHERE id % 7 = 3;
SELECT max(u), min(u), sum(id) FROM t;
SELECT g, max(u), min(u), max(s) FROM t GROUP BY g ORDER BY g;
