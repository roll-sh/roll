-- A set operation's ORDER BY, FETCH FIRST ... WITH TIES and INTO as PostgreSQL 18.6 has them (agent 361).
-- roll refused WITH TIES over a set operation or a VALUES list whatever its ORDER BY ("cannot be specified
-- without ORDER BY clause"); took any expression in a set operation's ORDER BY, where only its result columns
-- may be named (transformSetOperationStmt refuses what would be a resjunk target); gave an ORDER BY position
-- out of range no position; named the types that cannot be matched with their typmods (select_common_type
-- names the types alone, in CASE, COALESCE and VALUES too); and called an INTO in a later arm "not allowed
-- here".
CREATE TABLE a361r_a (i int, n numeric(6,2), t text, v varchar(5), c char(3), b bool);
CREATE TABLE a361r_b (i bigint, n numeric(8,3), t varchar(10), v varchar(8), c char(5), b bool);
INSERT INTO a361r_a VALUES (1, 1.50, 'x', 'ab', 'c', true), (2, 2.25, 'y', 'cd', 'd', false), (2, 2.25, 'y', 'cd', 'd', false), (NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO a361r_b VALUES (1, 1.500, 'x', 'ab', 'c', true), (3, 2.250, 'z', 'cdefg', 'd', NULL), (NULL, NULL, NULL, NULL, NULL, NULL);
-- WITH TIES by the set operation's own ORDER BY.
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 1 FETCH FIRST 1 ROW WITH TIES;
SELECT i FROM a361r_a UNION ALL SELECT i FROM a361r_b ORDER BY i FETCH FIRST 1 ROW WITH TIES;
SELECT i FROM a361r_a UNION ALL SELECT i FROM a361r_b ORDER BY i DESC NULLS LAST OFFSET 1 ROWS FETCH FIRST 2 ROWS WITH TIES;
(SELECT i FROM a361r_a) INTERSECT ALL (SELECT i FROM a361r_b) ORDER BY 1 DESC FETCH FIRST 1 ROW WITH TIES;
SELECT i, t FROM a361r_a EXCEPT ALL SELECT i, t FROM a361r_b ORDER BY t, i FETCH FIRST 1 ROW WITH TIES;
VALUES (1, 'a'), (1, 'b'), (2, 'c') ORDER BY 1 FETCH FIRST 1 ROW WITH TIES;
VALUES (1, 'a'), (1, 'b'), (2, 'c') ORDER BY column1 + 0 DESC FETCH FIRST 1 ROW WITH TIES;
SELECT * FROM (SELECT i FROM a361r_a UNION ALL SELECT i FROM a361r_b ORDER BY 1 FETCH FIRST 3 ROWS WITH TIES) s;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b FETCH FIRST 1 ROW WITH TIES;
VALUES (1), (1) FETCH FIRST 1 ROW WITH TIES;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 1 FETCH FIRST NULL ROWS WITH TIES;
-- ORDER BY: result columns by name or position, nothing else.
SELECT i AS x FROM a361r_a UNION SELECT i AS y FROM a361r_b ORDER BY x;
SELECT i AS x FROM a361r_a UNION SELECT i AS y FROM a361r_b ORDER BY (x) DESC NULLS LAST;
SELECT i AS x FROM a361r_a UNION SELECT i AS y FROM a361r_b ORDER BY "x" USING >;
SELECT i AS x FROM a361r_a UNION SELECT i AS y FROM a361r_b ORDER BY y;
SELECT i AS x FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY x + 1;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY abs(i);
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 1 + 0;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY i::bigint;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY (SELECT 1);
SELECT t FROM a361r_a UNION SELECT t FROM a361r_b ORDER BY t COLLATE "C";
SELECT i, t FROM a361r_a INTERSECT SELECT i, t FROM a361r_b ORDER BY i, i + 1, nosuch;
SELECT i, t FROM a361r_a INTERSECT SELECT i, t FROM a361r_b ORDER BY i + 1, i || t;
SELECT i, t FROM a361r_a EXCEPT ALL SELECT i, t FROM a361r_b ORDER BY t, 1, CASE WHEN i > 0 THEN 1 END;
SELECT i FROM a361r_a UNION ALL SELECT i FROM a361r_b ORDER BY i + 1;
(SELECT i FROM a361r_a ORDER BY i + 1 LIMIT 1) UNION ALL (SELECT i FROM a361r_b ORDER BY abs(i) LIMIT 1) ORDER BY 1;
SELECT * FROM (SELECT i FROM a361r_a UNION SELECT i FROM a361r_b) s ORDER BY i + 1;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 0;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 2;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY -1;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 1.5;
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 'i';
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY a361r_a.i;
VALUES (2, 'a'), (1, 'b') ORDER BY column1 + 1, 3;
-- The types that cannot be matched, named alone.
SELECT i FROM a361r_a UNION SELECT t FROM a361r_b;
SELECT n FROM a361r_a UNION ALL SELECT b FROM a361r_b;
SELECT v FROM a361r_a INTERSECT SELECT i FROM a361r_b;
SELECT c FROM a361r_a EXCEPT SELECT b FROM a361r_b;
SELECT CASE WHEN b THEN n ELSE b END FROM a361r_a;
SELECT COALESCE(v, b) FROM a361r_a;
SELECT ARRAY[n, b] FROM a361r_a;
VALUES (1.5::numeric(4,1)), (true);
SELECT GREATEST(c, i) FROM a361r_a;
SELECT CASE WHEN true THEN 1 WHEN false THEN 'a'::text ELSE 2 END;
SELECT ARRAY[[1, 2], [3, true]];
VALUES (1, 'a'), (2, 3), (true, 'c');
SELECT lag(1, 1, true) OVER ();
WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT true FROM r) SELECT * FROM r;
WITH RECURSIVE r(n, m) AS (SELECT 1, 1.5 UNION ALL SELECT n + 1, 'x'::text FROM r WHERE n < 3) SELECT * FROM r;
WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1.5 FROM r WHERE n < 3) SELECT * FROM r;
-- INTO belongs to the first SELECT.
SELECT i FROM a361r_a UNION SELECT i INTO a361r_y FROM a361r_b;
SELECT i FROM a361r_a UNION (SELECT i INTO a361r_y FROM a361r_b);
SELECT i FROM a361r_a UNION SELECT i FROM a361r_b INTERSECT SELECT i INTO a361r_y FROM a361r_b;
SELECT i INTO a361r_x FROM a361r_a UNION SELECT i FROM a361r_b ORDER BY 1;
SELECT * FROM a361r_x ORDER BY 1;
SELECT x FROM (SELECT 1 AS x INTO a361r_z) s;
DROP TABLE a361r_x;
DROP TABLE a361r_a, a361r_b;
