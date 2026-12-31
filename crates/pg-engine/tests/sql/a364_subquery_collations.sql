-- A scalar subquery of a type without collation has none: beside a column COLLATE "C" (a name's) it isn't another one.
SELECT count(*) > 0 FROM (SELECT relname||(SELECT 1) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT relname||(SELECT count(*) FROM pg_class) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT concat(relname,(SELECT 1)) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT format('%s%s',relname,(SELECT 1)) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT relname||(SELECT 'x'::text) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT relname||ARRAY(SELECT 1)::text FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT concat(relname, ARRAY(SELECT 1)) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT concat(relname, EXISTS(SELECT 1), 1 IN (SELECT 1)) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT concat(relname,(SELECT now()),(SELECT oid FROM pg_class LIMIT 1)) FROM pg_class ORDER BY 1) x;
SELECT count(*) > 0 FROM (SELECT concat(relname,(SELECT v FROM (VALUES (1)) q(v))) c FROM pg_class ORDER BY c) x;
SELECT concat('a' COLLATE "C",(SELECT 1)) < 'b' AS a, concat('a',(SELECT 1)) < 'b' COLLATE "C" AS b;
SELECT DISTINCT concat(n,(SELECT 1)) FROM (VALUES ('a'::name),('a')) q(n);
SELECT max(concat(n,(SELECT 1))) FROM (VALUES ('a'::name),('b')) q(n) GROUP BY concat(n,(SELECT 2)) ORDER BY 1;
SELECT count(*) > 0 FROM (SELECT relname || (SELECT 1) || (SELECT 2.5) || (SELECT true) || (SELECT NULL::int) FROM pg_class ORDER BY 1) x;
SELECT relname || (SELECT 1) FROM pg_class WHERE relname || (SELECT 1) = 'pg_class1' ORDER BY 1;
CREATE VIEW subcoll AS SELECT relname || (SELECT 1) AS n FROM pg_class;
SELECT n FROM subcoll WHERE n = 'pg_class1' ORDER BY n;
DROP VIEW subcoll;
SELECT string_agg(n || (SELECT 1), ',' ORDER BY n || (SELECT 1)) FROM (VALUES ('b'::name), ('a')) q(n);
SELECT n || (SELECT 1), row_number() OVER (ORDER BY n || (SELECT 1)) FROM (VALUES ('b'::name), ('a')) q(n) ORDER BY 1;
SELECT n || (SELECT 1) FROM (VALUES ('b'::name), ('a')) q(n) UNION SELECT 'c' ORDER BY 1;
-- One that has a collation still has it.
CREATE TABLE subcollt (a text COLLATE "POSIX");
INSERT INTO subcollt VALUES ('x');
SELECT (SELECT a FROM subcollt) || (SELECT 1) ORDER BY 1;
SELECT pg_collation_for((SELECT a FROM subcollt) || (SELECT 1)), pg_collation_for('a'::name || (SELECT 1));
DROP TABLE subcollt;
