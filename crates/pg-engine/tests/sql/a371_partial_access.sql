-- A partial GiST, SP-GiST, GIN or BRIN index's scan returns no row its condition leaves out,
-- also where it reads the table itself: under serializable reads, and for operator classes
-- without a search structure.
CREATE TABLE a371_p (id int PRIMARY KEY, r int4range, b box, p point, t text, v int[], a int);
INSERT INTO a371_p SELECT i, int4range(i % 300, i % 300 + 9), box(point(i % 300, 0), point(i % 300 + 9, 1)),
  point(i % 300, i % 7), 'w' || i % 300, ARRAY[i % 300, 1000 + i % 77], i % 200 FROM generate_series(1, 3000) i;
CREATE INDEX a371_p_r ON a371_p USING gist (r) WHERE a < 60;
CREATE INDEX a371_p_b ON a371_p USING gist (b) WHERE a < 60;
CREATE INDEX a371_p_p ON a371_p USING gist (p) WHERE a < 60;
CREATE INDEX a371_p_sr ON a371_p USING spgist (r) WHERE a < 50;
CREATE INDEX a371_p_sp ON a371_p USING spgist (p) WHERE a < 50;
CREATE INDEX a371_p_t ON a371_p USING spgist (t) WHERE a < 60;
CREATE INDEX a371_p_v ON a371_p USING gin (v) WHERE a < 60;
CREATE INDEX a371_p_i ON a371_p USING brin (id) WITH (pages_per_range = 1) WHERE a < 60;
ANALYZE a371_p;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT count(a), max(a) FROM a371_p WHERE t = 'w58' AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE t = 'w58' AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE r && int4range(58, 61) AND a < 60;
BEGIN ISOLATION LEVEL SERIALIZABLE;
EXPLAIN (COSTS OFF) SELECT count(a), max(a) FROM a371_p WHERE r && int4range(58, 61) AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE r && int4range(58, 61) AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE r && int4range(58, 61) AND a < 50;
SELECT count(a), max(a) FROM a371_p WHERE b && box '((58,0),(61,1))' AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE p <@ box '((58,0),(61,3))' AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE p <@ box '((58,0),(61,3))' AND a < 50;
SELECT count(a), max(a) FROM a371_p WHERE t = 'w58' AND a < 60;
SELECT count(a), max(a) FROM a371_p x JOIN (VALUES ('w58'), ('w158')) y(t) USING (t) WHERE a < 60;
COMMIT;
SET enable_bitmapscan = on;
SET enable_indexscan = off;
BEGIN ISOLATION LEVEL SERIALIZABLE;
EXPLAIN (COSTS OFF) SELECT count(a), max(a) FROM a371_p WHERE v @> ARRAY[58] AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE v @> ARRAY[58] AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE id BETWEEN 100 AND 300 AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE r && int4range(58, 61) AND a < 60;
SELECT count(a), max(a) FROM a371_p WHERE t = 'w58' AND a < 60;
COMMIT;
RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_indexscan;
DROP TABLE a371_p;
