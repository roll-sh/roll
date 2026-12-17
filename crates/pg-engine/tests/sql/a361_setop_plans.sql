-- A set operation's plan as PostgreSQL 18.6 makes it (agent 361). Its columns are Vars of no relation: as wide
-- as their types (numeric and text 32, char(4) 20), a type's modifier kept only where every arm has it. Under a
-- LIMIT the ORDER BY's bounded Sort over the hashed form can start sooner than the union's sorted forms. A
-- subquery that is a set operation, read as it is, is charged nothing for its scan. With hashing off and an
-- ORDER BY the columns don't lead, the union keeps its arms merged under the Sort. And where a sort key isn't
-- the plain column (varchar and a named composite sort by another type's operator class; an arm converted to
-- the set operation's types computes it in a Subquery Scan) the arms aren't merged, and a sorted INTERSECT's
-- rows are sorted again for an ORDER BY: which of equal values a UNION keeps follows that form.
CREATE TABLE a361t_a (id int, c char(4), n numeric, t text, n2 numeric(10,2), v varchar(8), e int2) WITH (autovacuum_enabled = off);
CREATE TABLE a361t_b (id int, c char(4), n numeric, t text, n2 numeric(12,2), v varchar(8), e int2) WITH (autovacuum_enabled = off);
INSERT INTO a361t_a SELECT g, 'x' || (g % 5), (g % 7) + CASE g % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END, 't' || g % 11, g % 7, 'v' || g % 9, g % 7 FROM generate_series(1, 2000) g;
INSERT INTO a361t_b SELECT g, 'x' || (g % 6), (g % 9) + CASE g % 3 WHEN 0 THEN 0.000 WHEN 1 THEN 0.0 ELSE 0.00 END, 't' || g % 13, g % 9, 'v' || g % 8, g % 9 FROM generate_series(1, 3000) g;
ANALYZE a361t_a; ANALYZE a361t_b;
CREATE TYPE a361t_pair AS (a int, b numeric);
SET max_parallel_workers_per_gather = 0;
-- The columns' widths: the types', from the Append up; the arms keep theirs.
EXPLAIN SELECT n FROM a361t_a UNION SELECT n FROM a361t_b;
EXPLAIN SELECT t, c FROM a361t_a UNION SELECT t, c FROM a361t_b ORDER BY 1;
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1;
EXPLAIN SELECT n2 FROM a361t_a UNION SELECT n2 FROM a361t_b ORDER BY 1;
EXPLAIN SELECT n2 FROM a361t_a UNION SELECT n2 FROM a361t_a ORDER BY 1;
EXPLAIN SELECT n, count(*) FROM (SELECT n FROM a361t_a UNION SELECT n FROM a361t_b) s GROUP BY n;
-- Under a LIMIT: few rows, the bounded Sort over the hashed form; many, the arms merged.
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1 LIMIT 3;
SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1 LIMIT 3;
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1 LIMIT 2000;
EXPLAIN SELECT n FROM (SELECT n FROM a361t_a UNION SELECT n FROM a361t_b) s ORDER BY 1 LIMIT 3;
SELECT n FROM (SELECT n FROM a361t_a UNION SELECT n FROM a361t_b) s ORDER BY 1 LIMIT 3;
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b LIMIT 3;
-- An OFFSET alone reads to the end: of the union's two sorted paths the one the other dominates isn't kept.
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1 OFFSET 5;
-- Past work_mem the hashed form spills: the arms merged start sooner than a bounded Sort over it.
SET work_mem = '64kB';
EXPLAIN SELECT id FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1 LIMIT 3;
EXPLAIN SELECT id, t FROM a361t_a UNION SELECT id, t FROM a361t_b ORDER BY 1, 2 LIMIT 3;
RESET work_mem;
-- A subquery read as it is: its scan free, the projection above costing its expressions; read in another
-- order, charged.
EXPLAIN SELECT n, n + 1 AS m FROM (SELECT n FROM a361t_a UNION SELECT n FROM a361t_b) s;
EXPLAIN SELECT id, b + 1 FROM (SELECT id, id % 7 AS b FROM a361t_a UNION SELECT id % 5, id % 6 FROM a361t_b) s;
EXPLAIN SELECT b, id FROM (SELECT id, id % 7 AS b FROM a361t_a UNION SELECT id % 5, id % 6 FROM a361t_b) s;
EXPLAIN SELECT id, b + 1 FROM (SELECT id, id % 7 AS b FROM a361t_a UNION SELECT id % 5, id % 6 FROM a361t_b) s ORDER BY 1;
-- Hashing off, an ORDER BY the columns don't lead: the arms merged under the Sort.
SET enable_hashagg = off;
EXPLAIN SELECT id, n FROM a361t_a UNION SELECT id, n FROM a361t_b ORDER BY 1 DESC;
EXPLAIN SELECT id, n FROM a361t_a UNION SELECT id, n FROM a361t_b ORDER BY 2;
-- A sort key that isn't the plain column: varchar, a named composite, a converted arm. No Merge Append; a
-- sorted INTERSECT sorted again. char(n) and an anonymous row are merged.
EXPLAIN (COSTS OFF) SELECT v FROM a361t_a UNION SELECT v FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT v FROM a361t_a INTERSECT SELECT v FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT t, v FROM a361t_a UNION SELECT t, v FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT c FROM a361t_a UNION SELECT c FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT c FROM a361t_a INTERSECT SELECT c FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT ROW(id % 50, n)::a361t_pair AS p FROM a361t_a UNION SELECT ROW(id % 50, n)::a361t_pair FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT ROW(id % 50, n)::a361t_pair AS p FROM a361t_a INTERSECT SELECT ROW(id % 50, n)::a361t_pair FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT ROW(id % 50, n) AS p FROM a361t_a UNION SELECT ROW(id % 50, n) FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT e FROM a361t_a UNION SELECT id FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT id FROM a361t_a INTERSECT SELECT e FROM a361t_b ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT t FROM a361t_a UNION SELECT v FROM a361t_b ORDER BY 1;
-- (The conversion shows above the arm's scan, not in it.)
EXPLAIN (VERBOSE, COSTS OFF) SELECT e FROM a361t_a EXCEPT ALL SELECT id FROM a361t_b;
EXPLAIN (COSTS OFF) SELECT x FROM (SELECT e FROM a361t_a UNION ALL SELECT id FROM a361t_b) s(x) GROUP BY x ORDER BY x;
-- The value kept follows the form: a named composite's numeric field (one Sort of the Append) and an anonymous
-- row's (the arms merged), over the same rows.
SELECT md5(string_agg(p::text, ',')), count(*) FROM (SELECT ROW(id % 50, n)::a361t_pair AS p FROM a361t_a UNION SELECT ROW(id % 50, n)::a361t_pair FROM a361t_b ORDER BY 1) s;
SELECT md5(string_agg(p::text, ',')), count(*) FROM (SELECT ROW(id % 50, n) AS p FROM a361t_a UNION SELECT ROW(id % 50, n) FROM a361t_b ORDER BY 1) s;
SELECT md5(string_agg(n::text || e, ',')), count(*) FROM (SELECT n, e FROM a361t_a UNION SELECT n, id FROM a361t_b ORDER BY 1, 2) s;
RESET enable_hashagg;
-- (VERBOSE: the hashed form's list under the ORDER BY's Sort, a converted arm's value with its conversion.)
EXPLAIN (VERBOSE, COSTS OFF) SELECT e, t FROM a361t_a UNION SELECT id, c FROM a361t_b ORDER BY 2, 1;
