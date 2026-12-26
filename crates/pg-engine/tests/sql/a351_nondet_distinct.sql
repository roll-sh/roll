-- DISTINCT and GROUP BY over a column under a nondeterministic collation (ICU, case-insensitive)
-- with a btree index on it (PostgreSQL 18.6): the index's order serves both (its pathkeys of the
-- column's collation), DISTINCT is a Unique or a HashAggregate, rows the collation finds equal
-- come out once, under an explicit COLLATE too. An index under another collation doesn't serve
-- them. DISTINCT ON alike.

CREATE COLLATION a351d_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a351d_t (id int, c text COLLATE a351d_ci, d text);
INSERT INTO a351d_t SELECT g, CASE g % 4 WHEN 0 THEN 'abc' WHEN 1 THEN 'ABC' WHEN 2 THEN 'Abc' ELSE 'xyz' END,
  CASE g % 3 WHEN 0 THEN 'q' ELSE 'Q' END FROM generate_series(1, 2000) g;
CREATE INDEX a351d_t_c ON a351d_t (c);
VACUUM ANALYZE a351d_t;

EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t;
SELECT count(*) FROM (SELECT DISTINCT c FROM a351d_t) s;
SELECT lower(c) FROM (SELECT DISTINCT c FROM a351d_t) s ORDER BY 1;
SELECT count(*) FROM (SELECT DISTINCT c, d FROM a351d_t) s;
SELECT count(*) FROM (SELECT DISTINCT c COLLATE "C" FROM a351d_t) s;

SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t;
SELECT c FROM (SELECT DISTINCT c FROM a351d_t) s;
EXPLAIN (COSTS OFF) SELECT c FROM a351d_t GROUP BY c;
SELECT c, count(*) FROM a351d_t GROUP BY c;
EXPLAIN (COSTS OFF) SELECT DISTINCT c, d FROM a351d_t;
SELECT lower(c), d, count(*) FROM (SELECT DISTINCT c, d COLLATE a351d_ci AS d FROM a351d_t) s GROUP BY 1, 2 ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t WHERE c > 'a';
SELECT c FROM (SELECT DISTINCT c FROM a351d_t WHERE c > 'a') s;
EXPLAIN (COSTS OFF) SELECT DISTINCT ON (c) c, id FROM a351d_t ORDER BY c, id;
SELECT DISTINCT ON (c) c, id FROM a351d_t ORDER BY c, id;

SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t;
SELECT c FROM (SELECT DISTINCT c FROM a351d_t) s;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t ORDER BY c;
SELECT DISTINCT c FROM a351d_t ORDER BY c;
SELECT DISTINCT c, d FROM a351d_t ORDER BY c, d;
SELECT DISTINCT c FROM a351d_t WHERE id <= 12 ORDER BY c;
-- (Collation groups interleaved: the Sort is a real one, its equal run's first row another than
-- the first read, the one a Unique keeps.)
CREATE TABLE a351d_m (id int, c text COLLATE a351d_ci);
INSERT INTO a351d_m SELECT g, CASE WHEN g % 2 = 0 THEN (ARRAY['ab', 'AB', 'Ab'])[1 + (g / 2) % 3] ELSE (ARRAY['cd', 'CD', 'Cd'])[1 + (g / 2) % 3] END FROM generate_series(1, 60) g;
CREATE TABLE a351d_w (id int, c text COLLATE a351d_ci);
INSERT INTO a351d_w SELECT g, (ARRAY['zz', 'ab', 'ZZ', 'AB', 'mm', 'Ab', 'MM', 'aB'])[1 + (g * 3) % 8] FROM generate_series(1, 400) g;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_m;
SELECT c FROM (SELECT DISTINCT c FROM a351d_m) s;
SELECT DISTINCT c FROM a351d_w ORDER BY c;
SELECT c, count(*) FROM a351d_w GROUP BY c ORDER BY c;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP INDEX a351d_t_c;
CREATE INDEX a351d_t_cc ON a351d_t (c COLLATE "C");
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a351d_t;
SELECT count(*) FROM (SELECT DISTINCT c FROM a351d_t) s;
RESET enable_hashagg;
