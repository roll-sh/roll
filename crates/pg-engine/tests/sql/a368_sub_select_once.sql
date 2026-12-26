-- Sub-selects run for each outer row whose DISTINCT, set operation or grouping takes its form from the plan:
-- the rows and their order are every run's alike, under each setting the statement runs in.
CREATE TABLE so (id int PRIMARY KEY, x int, y int);
INSERT INTO so SELECT i, i % 7, i % 12 FROM generate_series(1, 24) i;
CREATE TABLE st (id int PRIMARY KEY, a int, b int, s text, n numeric);
INSERT INTO st SELECT i, i * 7 % 9, i % 12, 's' || i % 4, CASE i % 3 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 ELSE 2 END FROM generate_series(1, 600) i;
CREATE INDEX st_b ON st (b);
CREATE TABLE su (id int PRIMARY KEY, a int, b int);
INSERT INTO su SELECT i, i * 5 % 11, i % 12 FROM generate_series(1, 600) i;
CREATE INDEX su_b ON su (b);
VACUUM ANALYZE so;
VACUUM ANALYZE st;
VACUUM ANALYZE su;
SELECT id, x IN (SELECT DISTINCT a FROM st WHERE b = y) AS i FROM so ORDER BY id;
SELECT id, ARRAY(SELECT DISTINCT a FROM st WHERE b = y ORDER BY a DESC LIMIT 3) AS l FROM so WHERE id < 8 ORDER BY id;
SELECT id, ARRAY(SELECT s.n FROM (SELECT DISTINCT n FROM st WHERE b = y ORDER BY n) s) AS l FROM so WHERE id < 8 ORDER BY id;
SELECT id, ARRAY(SELECT a FROM st WHERE b = y INTERSECT SELECT a FROM su WHERE b = y ORDER BY 1) AS l FROM so WHERE id < 8 ORDER BY id;
SELECT id, ARRAY(SELECT a FROM st WHERE b = y EXCEPT SELECT a FROM su WHERE b = y AND a > x ORDER BY 1 LIMIT 4) AS l FROM so WHERE id < 8 ORDER BY id;
SELECT id, ARRAY(SELECT a FROM st WHERE b = y UNION SELECT a FROM su WHERE b = y ORDER BY 1 DESC LIMIT 4) AS l FROM so WHERE id < 8 ORDER BY id;
SELECT id, (SELECT string_agg(concat(a, '/', s, ':', c), ' ' ORDER BY a, s) FROM (SELECT a, s, count(*) c FROM st WHERE b = y GROUP BY ROLLUP (a, s)) g WHERE a < 2 OR a IS NULL) AS l FROM so WHERE id < 5 ORDER BY id;
-- The same statements where nothing may hash, then where nothing may sort: the kept answers are of the settings.
SET enable_hashagg = off;
SELECT id, ARRAY(SELECT DISTINCT a FROM st WHERE b = y) AS l FROM so WHERE id < 5 ORDER BY id;
SELECT id, ARRAY(SELECT a FROM st WHERE b = y EXCEPT SELECT a FROM su WHERE b = y AND a > x) AS l FROM so WHERE id < 5 ORDER BY id;
RESET enable_hashagg;
SET enable_sort = off;
SELECT id, ARRAY(SELECT DISTINCT a FROM st WHERE b = y) AS l FROM so WHERE id < 5 ORDER BY id;
SELECT id, ARRAY(SELECT a FROM st WHERE b = y EXCEPT SELECT a FROM su WHERE b = y AND a > x) AS l FROM so WHERE id < 5 ORDER BY id;
RESET enable_sort;
SELECT id, ARRAY(SELECT DISTINCT a FROM st WHERE b = y) AS l FROM so WHERE id < 5 ORDER BY id;
