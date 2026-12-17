-- A set operation runs in the form the statement's plan has it (agent 361). A UNION's sorted form is a Unique
-- over its rows sorted on every column, in the select list's order (generate_union_paths): over one Sort of
-- the Append, or over a Merge Append of each arm sorted. An ORDER BY above that those columns lead takes it
-- when it costs less than hashing and sorting, directly or through a subquery. The rows then come out in
-- that order (every column's, not the ORDER BY's alone), and of values that are equal but differ (1.0 and
-- 1.00, a bpchar's trailing spaces, a nondeterministic collation's) the one kept is the first in that form's
-- order: the quicksort's, or the Merge Append's heap's (a replaced root stays the root on a tie). roll ran
-- the set operation as it would be planned alone (hashed) and sorted what that kept.
CREATE TABLE a361s_a (id int, c char(4), n numeric, t text) WITH (autovacuum_enabled = off);
CREATE TABLE a361s_b (id int, c char(4), n numeric, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361s_a VALUES (1, 'cd', 1.0, 'x'), (2, 'ab', 2.00, 'y'), (3, 'zz', 3, 'z');
INSERT INTO a361s_b VALUES (1, 'cd  ', 1.00, 'x'), (2, 'ab ', 2.0, 'y'), (4, 'cd', 1.000, 'w');
CREATE TABLE a361s_big (id int, c char(4), n numeric, t text) WITH (autovacuum_enabled = off);
CREATE TABLE a361s_big2 (id int, c char(4), n numeric, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361s_big SELECT g, CASE g % 3 WHEN 0 THEN 'x' WHEN 1 THEN 'x ' ELSE 'x  ' END || (g % 5), CASE g % 3 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE 1.000 END + (g % 7), 't' || g % 11 FROM generate_series(1, 2000) g;
INSERT INTO a361s_big2 SELECT g, CASE g % 4 WHEN 0 THEN 'x  ' WHEN 1 THEN 'x' ELSE 'x ' END || (g % 6), CASE g % 4 WHEN 0 THEN 1.000 WHEN 1 THEN 1.0 ELSE 1.00 END + (g % 9), 't' || g % 13 FROM generate_series(1, 3000) g;
CREATE COLLATION a361s_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a361s_c (id int, c text COLLATE a361s_ci) WITH (autovacuum_enabled = off);
INSERT INTO a361s_c SELECT g, CASE (g * 7) % 5 WHEN 0 THEN 'abc' WHEN 1 THEN 'ABC' WHEN 2 THEN 'Abc' WHEN 3 THEN 'xyz' ELSE 'XYZ' END FROM generate_series(1, 60) g;
CREATE TABLE a361s_p (id int, b bpchar, n numeric) WITH (autovacuum_enabled = off);
INSERT INTO a361s_p VALUES (1, 'ab  ', 1.0), (2, 'ab', 1.00), (3, 'ab ', 1.000), (4, 'cd', 2.00), (5, 'cd  ', 2.0), (6, 'aa', 3), (7, 'ab', 3.0);
INSERT INTO a361s_p SELECT 7 + g, CASE g % 3 WHEN 0 THEN 'x' WHEN 1 THEN 'x ' ELSE 'x   ' END, CASE g % 3 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE 1.000 END + (g % 4) FROM generate_series(1, 40) g;
CREATE TABLE a361s_n1 (a int, b int) WITH (autovacuum_enabled = off);
CREATE TABLE a361s_n2 (a int, b int) WITH (autovacuum_enabled = off);
INSERT INTO a361s_n1 SELECT CASE WHEN g % 7 = 0 THEN NULL ELSE g % 50 END, g % 11 FROM generate_series(1, 2000) g;
INSERT INTO a361s_n2 SELECT CASE WHEN g % 5 = 0 THEN NULL ELSE g % 60 END, g % 13 FROM generate_series(1, 3000) g;
CREATE TABLE a361s_i1 (id int, y text COLLATE "en-x-icu", n numeric, c char(6)) WITH (autovacuum_enabled = off);
CREATE TABLE a361s_i2 (id int, y text COLLATE "en-x-icu", n numeric, c char(6)) WITH (autovacuum_enabled = off);
INSERT INTO a361s_i1 SELECT g, CASE g % 4 WHEN 0 THEN 'b' WHEN 1 THEN 'B' WHEN 2 THEN 'a' ELSE 'C' END || (g % 500), (g % 700) + CASE g % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END, CASE g % 2 WHEN 0 THEN 'x' ELSE 'x  ' END || (g % 90) FROM generate_series(1, 4000) g;
INSERT INTO a361s_i2 SELECT g, CASE g % 4 WHEN 0 THEN 'B' WHEN 1 THEN 'b' WHEN 2 THEN 'a' ELSE 'c' END || (g % 450), (g % 650) + CASE g % 3 WHEN 0 THEN 0.000 WHEN 1 THEN 0.0 ELSE 0.00 END, CASE g % 2 WHEN 0 THEN 'x ' ELSE 'x' END || (g % 80) FROM generate_series(1, 5000) g;
ANALYZE a361s_a; ANALYZE a361s_b; ANALYZE a361s_big; ANALYZE a361s_big2; ANALYZE a361s_c; ANALYZE a361s_p; ANALYZE a361s_n1; ANALYZE a361s_n2; ANALYZE a361s_i1; ANALYZE a361s_i2;
SET max_parallel_workers_per_gather = 0;
-- The row order: an ORDER BY on the first of two columns; the Unique's rows are in both columns' order.
EXPLAIN (COSTS OFF) SELECT id % 5 AS a, id % 7 AS b FROM a361s_big UNION SELECT id % 5, id % 6 FROM a361s_big2 ORDER BY 1;
SELECT id % 5 AS a, id % 7 AS b FROM a361s_big UNION SELECT id % 5, id % 6 FROM a361s_big2 ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT id % 5 AS a, id % 7 AS b FROM a361s_big UNION SELECT id % 5, id % 6 FROM a361s_big2 ORDER BY 1;
-- The value kept, a Merge Append of two arms; the arms swapped.
EXPLAIN (COSTS OFF) SELECT n FROM a361s_a UNION SELECT n FROM a361s_b ORDER BY 1;
SELECT n FROM a361s_a UNION SELECT n FROM a361s_b ORDER BY 1;
SELECT n FROM a361s_b UNION SELECT n FROM a361s_a ORDER BY 1;
SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1;
SELECT n FROM a361s_big2 UNION SELECT n FROM a361s_big ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1;
-- bpchar and numeric together; the bytes kept.
EXPLAIN (COSTS OFF) SELECT c, n FROM a361s_big UNION SELECT c, n FROM a361s_big2 ORDER BY 1;
SELECT c, octet_length(c), n FROM (SELECT c, n FROM a361s_big UNION SELECT c, n FROM a361s_big2 ORDER BY 1) z;
-- Three arms.
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 UNION SELECT n FROM a361s_a ORDER BY 1;
SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 UNION SELECT n FROM a361s_a ORDER BY 1;
-- One Sort of the Append (both arms the same table).
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big WHERE id < 300 UNION SELECT n FROM a361s_big ORDER BY 1;
SELECT n FROM a361s_big WHERE id < 300 UNION SELECT n FROM a361s_big ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_big WHERE id < 300 UNION SELECT n FROM a361s_big ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT c FROM a361s_big WHERE id < 300 UNION SELECT c FROM a361s_big ORDER BY 1;
SELECT c, octet_length(c) FROM (SELECT c FROM a361s_big WHERE id < 300 UNION SELECT c FROM a361s_big ORDER BY 1) z;
-- A nondeterministic collation.
EXPLAIN (COSTS OFF) SELECT c FROM a361s_c WHERE id < 20 UNION SELECT c FROM a361s_c ORDER BY 1;
SELECT c FROM a361s_c WHERE id < 20 UNION SELECT c FROM a361s_c ORDER BY 1;
SELECT c FROM a361s_c WHERE id > 40 UNION SELECT c FROM a361s_c WHERE id < 30 ORDER BY 1;
-- A bpchar's trailing spaces (agent 351's cases): the value alone, a computed column above, numerics beside.
EXPLAIN (COSTS OFF) SELECT b FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1;
SELECT b, octet_length(b) FROM (SELECT b FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1) z;
EXPLAIN (COSTS OFF) SELECT b, octet_length(b) FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1;
SELECT b, octet_length(b) FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1;
SELECT n, n::text FROM (SELECT n FROM a361s_p WHERE id < 10 UNION SELECT n FROM a361s_p) s ORDER BY 1;
SELECT b, n FROM a361s_p WHERE id < 8 UNION SELECT b, n FROM a361s_p ORDER BY 1, 2;
-- Through a subquery: the value alone, a computed column, a filter above.
EXPLAIN (COSTS OFF) SELECT n FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s ORDER BY 1;
SELECT n FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT n, n + 1 AS m FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s ORDER BY 1;
SELECT n, n + 1 AS m FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT n FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s WHERE n > 3 ORDER BY 1;
SELECT n FROM (SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2) s WHERE n > 3 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT a, b, a + b AS ab FROM (SELECT id % 5 AS a, id % 7 AS b FROM a361s_big UNION SELECT id % 5, id % 6 FROM a361s_big2) s ORDER BY 1;
SELECT a, b, a + b AS ab FROM (SELECT id % 5 AS a, id % 7 AS b FROM a361s_big UNION SELECT id % 5, id % 6 FROM a361s_big2) s ORDER BY 1;
-- An ORDER BY the columns don't lead, or descending: hashed, then sorted.
EXPLAIN (COSTS OFF) SELECT c, n FROM a361s_a UNION SELECT c, n FROM a361s_b ORDER BY 2, 1;
SELECT c, n FROM a361s_a UNION SELECT c, n FROM a361s_b ORDER BY 2, 1;
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1 DESC;
SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1 DESC;
-- Values that could differ and don't (every value at one scale): the groups' rows are sorted, not every row. Rows
-- mostly distinct, at one scale and at several (the lengths show which were kept).
EXPLAIN (COSTS OFF) SELECT (id % 7)::numeric AS u FROM a361s_big UNION SELECT (id % 9)::numeric FROM a361s_big2 ORDER BY 1;
SELECT (id % 7)::numeric AS u FROM a361s_big UNION SELECT (id % 9)::numeric FROM a361s_big2 ORDER BY 1;
SELECT count(*), sum(length(u::text)) FROM (SELECT id::numeric AS u FROM a361s_big UNION SELECT (id + 1000)::numeric FROM a361s_big2 ORDER BY 1) s;
SELECT count(*), sum(length(u::text)) FROM (SELECT id + n AS u FROM a361s_big UNION SELECT id + n FROM a361s_big2 ORDER BY 1) s;
-- The sorted form is ascending, NULLs last, whatever the ORDER BY (agent 360's cases): a column with NULLs in
-- order as it is; descending or NULLS FIRST, a Sort above the hashed form.
EXPLAIN (COSTS OFF) (SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a;
(SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a OFFSET 600;
EXPLAIN (COSTS OFF) (SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a DESC, b;
(SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a DESC, b LIMIT 20;
EXPLAIN (COSTS OFF) (SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a NULLS FIRST, b;
(SELECT a, b FROM a361s_n1 UNION SELECT a, b FROM a361s_n2) ORDER BY a NULLS FIRST, b LIMIT 20;
-- Three arms of a bpchar column: one group whatever the trailing spaces.
SELECT count(*) FROM (SELECT b FROM a361s_p UNION SELECT b FROM a361s_p WHERE id > 1 UNION SELECT b FROM a361s_p WHERE id > 2) s;
SELECT b, octet_length(b) FROM (SELECT b FROM a361s_p UNION SELECT b FROM a361s_p WHERE id > 1 UNION SELECT b FROM a361s_p WHERE id > 2) s ORDER BY 1;
SELECT count(*) FROM (SELECT b FROM a361s_p WHERE id > 1 UNION (SELECT b FROM a361s_p UNION SELECT b FROM a361s_p WHERE id > 2)) s;
-- Past work_mem the form's Sorts go to disk as the plan's do (the arms are read into them a row at a time).
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1;
SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2 ORDER BY 1;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT c, n FROM a361s_big UNION SELECT c, n FROM a361s_big2 ORDER BY 1;
SELECT count(*), sum(octet_length(c)), sum(length(n::text)) FROM (SELECT c, n FROM a361s_big UNION SELECT c, n FROM a361s_big2 ORDER BY 1) s;
SELECT count(*), sum(length(u::text)) FROM (SELECT id + n AS u FROM a361s_big UNION SELECT id + n FROM a361s_big2 ORDER BY 1) s;
SELECT count(*), sum(a), sum(b) FROM (SELECT id AS a, id % 7 AS b FROM a361s_big UNION SELECT id + 1000, id % 6 FROM a361s_big2 ORDER BY 1) s;
RESET work_mem;
-- Planned sorted alone.
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2;
SELECT n FROM a361s_big UNION SELECT n FROM a361s_big2;
-- One Sort of the Append, planned alone (agent 351's cases: a bpchar's trailing spaces, numerics).
EXPLAIN (COSTS OFF) SELECT b, octet_length(b) FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1;
SELECT b, octet_length(b) FROM (SELECT b FROM a361s_p WHERE id < 8 UNION SELECT b FROM a361s_p) s ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT n, n::text FROM (SELECT n FROM a361s_p WHERE id < 10 UNION SELECT n FROM a361s_p) s ORDER BY 1;
SELECT n, n::text FROM (SELECT n FROM a361s_p WHERE id < 10 UNION SELECT n FROM a361s_p) s ORDER BY 1;
-- A sorted INTERSECT and EXCEPT: the left input's first row in its Sort's order.
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big INTERSECT SELECT n FROM a361s_big2 ORDER BY 1;
SELECT n FROM a361s_big INTERSECT SELECT n FROM a361s_big2 ORDER BY 1;
SELECT n FROM a361s_big2 INTERSECT SELECT n FROM a361s_big ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT n FROM a361s_big2 EXCEPT SELECT n FROM a361s_big WHERE n < 5 ORDER BY 1;
SELECT n FROM a361s_big2 EXCEPT SELECT n FROM a361s_big WHERE n < 5 ORDER BY 1;
EXPLAIN (COSTS OFF) (SELECT a, b FROM a361s_n1 INTERSECT SELECT a, b FROM a361s_n2) ORDER BY b DESC, a;
(SELECT a, b FROM a361s_n1 INTERSECT SELECT a, b FROM a361s_n2) ORDER BY b DESC, a LIMIT 20;
EXPLAIN (COSTS OFF) (SELECT a, b FROM a361s_n1 INTERSECT SELECT a, b FROM a361s_n2) ORDER BY a;
(SELECT a, b FROM a361s_n1 INTERSECT SELECT a, b FROM a361s_n2) ORDER BY a OFFSET 380;
-- A sorted INTERSECT / EXCEPT reads its inputs into its Sorts past work_mem, and counts the second into the
-- first's groups within it: the same rows either way (a numeric's scale, a bpchar's spaces, an ICU collation's
-- order), and at 64kB each Sort's rows and Disk as the plan's.
SELECT md5(string_agg(y, ',')), count(*) FROM (SELECT y FROM a361s_i1 INTERSECT SELECT y FROM a361s_i2 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i1 INTERSECT SELECT n FROM a361s_i2 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i2 EXCEPT SELECT n FROM a361s_i1 WHERE n < 300 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i1 INTERSECT ALL SELECT n FROM a361s_i2 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i2 EXCEPT ALL SELECT n FROM a361s_i1 WHERE n < 300 ORDER BY 1) s;
SELECT md5(string_agg(c || octet_length(c), ',')), count(*) FROM (SELECT c FROM a361s_i1 INTERSECT SELECT c FROM a361s_i2 ORDER BY 1) s;
SET work_mem = '64kB';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT y FROM a361s_i1 INTERSECT SELECT y FROM a361s_i2 ORDER BY 1;
SELECT md5(string_agg(y, ',')), count(*) FROM (SELECT y FROM a361s_i1 INTERSECT SELECT y FROM a361s_i2 ORDER BY 1) s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_i1 INTERSECT SELECT n FROM a361s_i2 ORDER BY 1;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i1 INTERSECT SELECT n FROM a361s_i2 ORDER BY 1) s;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_i2 EXCEPT SELECT n FROM a361s_i1 WHERE n < 300 ORDER BY 1;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i2 EXCEPT SELECT n FROM a361s_i1 WHERE n < 300 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i1 INTERSECT ALL SELECT n FROM a361s_i2 ORDER BY 1) s;
SELECT md5(string_agg(n::text, ',')), count(*) FROM (SELECT n FROM a361s_i2 EXCEPT ALL SELECT n FROM a361s_i1 WHERE n < 300 ORDER BY 1) s;
SELECT md5(string_agg(c || octet_length(c), ',')), count(*) FROM (SELECT c FROM a361s_i1 INTERSECT SELECT c FROM a361s_i2 ORDER BY 1) s;
RESET work_mem;
RESET enable_hashagg;
-- A hashed INTERSECT / EXCEPT keeps a row a group of its first input and counts the second: the first row read
-- of a group, as many times as the operation keeps it.
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT n FROM a361s_i1 INTERSECT SELECT n FROM a361s_i2;
SELECT count(*), sum(length(n::text)), sum(n) FROM (SELECT n FROM a361s_i1 INTERSECT SELECT n FROM a361s_i2) s;
SELECT count(*), sum(length(n::text)), sum(n) FROM (SELECT n FROM a361s_i2 EXCEPT SELECT n FROM a361s_i1 WHERE n < 300) s;
SELECT count(*), sum(length(n::text)), sum(n) FROM (SELECT n FROM a361s_i1 INTERSECT ALL SELECT n FROM a361s_i2) s;
SELECT count(*), sum(length(n::text)), sum(n) FROM (SELECT n FROM a361s_i2 EXCEPT ALL SELECT n FROM a361s_i1 WHERE n < 300) s;
SELECT count(*), sum(octet_length(c)) FROM (SELECT c FROM a361s_i1 INTERSECT SELECT c FROM a361s_i2) s;
SELECT id % 7 AS g FROM a361s_i1 INTERSECT ALL SELECT id % 5 FROM a361s_i2 WHERE id < 40;
SELECT n FROM a361s_i1 WHERE id < 0 INTERSECT SELECT n / (id - id) FROM a361s_i2;
-- Composites the same way: hashed, a row a group; sorted, the first input's first row in its Sort's order (the
-- numeric field's scale shows which).
CREATE TYPE a361s_pair AS (a int, b numeric);
SELECT count(*), sum(length(((p).b)::text)) FROM (SELECT ROW(id % 50, n)::a361s_pair AS p FROM a361s_i1 INTERSECT SELECT ROW(id % 50, n)::a361s_pair FROM a361s_i2) s;
SELECT count(*), sum(length(((p).b)::text)) FROM (SELECT ROW(id % 50, n)::a361s_pair AS p FROM a361s_i2 EXCEPT ALL SELECT ROW(id % 50, n)::a361s_pair FROM a361s_i1) s;
SET enable_hashagg = off;
SELECT md5(string_agg(p::text, ',')), count(*) FROM (SELECT ROW(id % 50, n)::a361s_pair AS p FROM a361s_i1 INTERSECT SELECT ROW(id % 50, n)::a361s_pair FROM a361s_i2 ORDER BY 1) s;
SELECT md5(string_agg(p::text, ',')), count(*) FROM (SELECT ROW(id % 50, n)::a361s_pair AS p FROM a361s_i2 EXCEPT ALL SELECT ROW(id % 50, n)::a361s_pair FROM a361s_i1 ORDER BY 1) s;
RESET enable_hashagg;
