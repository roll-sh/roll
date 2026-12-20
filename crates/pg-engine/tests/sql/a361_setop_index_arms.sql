-- A sorted set operation's arms read in an index's order (agent 361). PostgreSQL 18.6 plans each arm with the
-- set operation's pathkeys (every column ascending) and takes the arm's cheapest path in that order, an index
-- path or the cheapest path sorted (generate_union_paths / generate_nonunion_paths): a SetOp over two Index
-- Only Scans, a UNION's Merge Append of them. roll sorted a Seq Scan for every arm. An INTERSECT's and an
-- EXCEPT's arms take the index order now where the form over it costs less, for columns whose equal values
-- are the same value (ints, dates, text under a deterministic collation); numeric and bpchar arms stay sorted
-- (which of 1.0 and 1.00 is kept must not follow an index's order among equal keys). A UNION's arms too, each
-- on its own (an arm of a UNION under it, or of a UNION ALL, is one of its arms): the executor merges the
-- ordered arms as it reads them, with the other arms' distinct rows sorted.
CREATE TABLE a361z_a (id int PRIMARY KEY, v int, t text, d date, n numeric, c char(4), w int) WITH (autovacuum_enabled = off);
CREATE TABLE a361z_b (id int PRIMARY KEY, v int, t text, d date, n numeric, c char(4), w int) WITH (autovacuum_enabled = off);
INSERT INTO a361z_a SELECT g, CASE WHEN g % 50 = 0 THEN NULL ELSE g % 300 END, 't' || g % 200, DATE '2026-01-01' + g % 90, (g % 40) + 0.0, 'c' || g % 30, CASE WHEN g % 50 = 0 THEN NULL ELSE g % 300 END FROM generate_series(1, 3000) g;
INSERT INTO a361z_b SELECT g, CASE WHEN g % 40 = 0 THEN NULL ELSE g % 250 END, 't' || g % 150, DATE '2026-02-01' + g % 90, (g % 60) + 0.00, 'c' || g % 20 || ' ', CASE WHEN g % 40 = 0 THEN NULL ELSE g % 250 END FROM generate_series(1, 4000) g;
CREATE INDEX a361z_av ON a361z_a (v);
CREATE INDEX a361z_bv ON a361z_b (v DESC);
CREATE INDEX a361z_at ON a361z_a (t);
CREATE INDEX a361z_bt ON a361z_b (t);
CREATE INDEX a361z_ad ON a361z_a (d);
CREATE INDEX a361z_bd ON a361z_b (d);
CREATE INDEX a361z_an ON a361z_a (n);
CREATE INDEX a361z_bn ON a361z_b (n);
CREATE INDEX a361z_vt ON a361z_a (v, t);
CREATE INDEX a361z_aw ON a361z_a (w NULLS FIRST);
CREATE INDEX a361z_bw ON a361z_b (w NULLS FIRST);
VACUUM (ANALYZE) a361z_a;
VACUUM (ANALYZE) a361z_b;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
-- INTERSECT and EXCEPT: a SetOp over the arms' index scans; a UNION: their Merge Append.
EXPLAIN (COSTS OFF) SELECT id FROM a361z_a INTERSECT SELECT id FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT v FROM a361z_a EXCEPT ALL SELECT v FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT id FROM a361z_a UNION SELECT v FROM a361z_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT t FROM a361z_a INTERSECT ALL SELECT t FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT d FROM a361z_a EXCEPT SELECT d FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT v, t FROM a361z_a INTERSECT SELECT v, t FROM a361z_b;
-- An index whose NULLs come first isn't in the set operation's order: sorted.
EXPLAIN (COSTS OFF) SELECT w FROM a361z_a INTERSECT SELECT w FROM a361z_b;
EXPLAIN SELECT id FROM a361z_a INTERSECT SELECT id FROM a361z_b;
EXPLAIN SELECT id FROM a361z_a UNION SELECT id FROM a361z_b;
-- Rows: NULLs (last in the index's order as in the Sort's) and duplicates.
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_a INTERSECT SELECT v FROM a361z_b) s;
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_a INTERSECT ALL SELECT v FROM a361z_b) s;
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_a EXCEPT ALL SELECT v FROM a361z_b) s;
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_b EXCEPT SELECT v FROM a361z_a) s;
SELECT count(*), sum(id) FROM (SELECT id FROM a361z_a UNION SELECT v FROM a361z_b ORDER BY 1) s;
SELECT * FROM (SELECT id FROM a361z_a UNION SELECT v FROM a361z_b ORDER BY 1) s LIMIT 5 OFFSET 298;
SELECT md5(string_agg(t, ',')), count(*) FROM (SELECT t FROM a361z_a INTERSECT ALL SELECT t FROM a361z_b) s;
SELECT min(d), max(d), count(*) FROM (SELECT d FROM a361z_a EXCEPT SELECT d FROM a361z_b) s;
SELECT * FROM (SELECT v FROM a361z_a INTERSECT SELECT v FROM a361z_b) s ORDER BY v NULLS FIRST LIMIT 3;
SELECT count(*), count(w), sum(w) FROM (SELECT w FROM a361z_a INTERSECT ALL SELECT w FROM a361z_b) s;
SELECT count(*), sum(v), md5(string_agg(t, ',' ORDER BY v, t)) FROM (SELECT v, t FROM a361z_a INTERSECT SELECT v, t FROM a361z_b) s;
-- Equal values that differ: the first input's is kept (40.0 against 40.00; 'c5' against 'c5 ').
SELECT md5(string_agg(n::text, ',' ORDER BY n)), count(*) FROM (SELECT n FROM a361z_a INTERSECT SELECT n FROM a361z_b) s;
SELECT md5(string_agg(n::text, ',' ORDER BY n)), count(*) FROM (SELECT n FROM a361z_b INTERSECT SELECT n FROM a361z_a) s;
SELECT md5(string_agg('[' || c || ']', ',' ORDER BY c)), sum(octet_length(c::text)), count(*) FROM (SELECT c FROM a361z_a INTERSECT SELECT c FROM a361z_b) s;
-- A UNION of a UNION, and a UNION ALL under a UNION, are one list of arms; an index of few values.
EXPLAIN (COSTS OFF) SELECT id FROM a361z_a UNION SELECT id FROM a361z_b UNION SELECT v FROM a361z_a;
EXPLAIN (COSTS OFF) SELECT v FROM a361z_a UNION ALL SELECT id FROM a361z_b UNION SELECT id FROM a361z_a;
SELECT count(*), count(id), sum(id) FROM (SELECT id FROM a361z_a UNION SELECT id FROM a361z_b UNION SELECT v FROM a361z_a) s;
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_a UNION ALL SELECT id FROM a361z_b UNION SELECT id FROM a361z_a) s;
SELECT * FROM (SELECT v FROM a361z_a UNION SELECT v FROM a361z_b ORDER BY 1) s LIMIT 6 OFFSET 296;
-- An arm with no index in the order (an expression; an index whose NULLs come first) is sorted and merged
-- with those that have one; text arms merge under their collation.
EXPLAIN (COSTS OFF) SELECT id FROM a361z_a UNION SELECT v + 0 FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT w FROM a361z_a UNION SELECT v FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT v FROM a361z_a UNION ALL SELECT id FROM a361z_b UNION SELECT w FROM a361z_b;
EXPLAIN (COSTS OFF) SELECT t FROM a361z_a UNION SELECT t FROM a361z_b;
SELECT count(*), count(id), sum(id) FROM (SELECT id FROM a361z_a UNION SELECT v + 0 FROM a361z_b) s;
SELECT count(*), count(w), sum(w) FROM (SELECT w FROM a361z_a UNION SELECT v FROM a361z_b) s;
SELECT count(*), count(v), sum(v) FROM (SELECT v FROM a361z_a UNION ALL SELECT id FROM a361z_b UNION SELECT w FROM a361z_b) s;
SELECT * FROM (SELECT w FROM a361z_a UNION SELECT v FROM a361z_b ORDER BY 1) s LIMIT 6 OFFSET 296;
SELECT md5(string_agg(t, ',')), count(*) FROM (SELECT t FROM a361z_a UNION SELECT t FROM a361z_b) s;
RESET enable_hashagg;
-- Hashing on: hashed, the arms as they were.
EXPLAIN (COSTS OFF) SELECT v FROM a361z_a INTERSECT SELECT v FROM a361z_b;
-- Under an ORDER BY the sorted form wins with hashing on, and a UNION of a UNION's three arms are ordered as
-- one list (the UNION under it, planned alone, is hashed).
EXPLAIN (COSTS OFF) SELECT id FROM a361z_a UNION SELECT id FROM a361z_b UNION SELECT v FROM a361z_a ORDER BY 1;
SELECT count(*), count(id), sum(id) FROM (SELECT id FROM a361z_a UNION SELECT id FROM a361z_b UNION SELECT v FROM a361z_a ORDER BY 1) s;
