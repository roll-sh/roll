-- Parameters of a domain type: declared by PREPARE (its value checked as EXECUTE coerces it, a bare
-- $n reading as the domain) or typed by where they go (an INSERT's or UPDATE's domain column), as
-- pg_prepared_statements, result columns and CREATE TABLE AS EXECUTE see them; a statement that
-- returns no rows lists no result types once executed.
CREATE DOMAIN a352pd_d AS int CHECK (VALUE > 0);
CREATE DOMAIN a352pd_t AS text;
CREATE TABLE a352pd_t1 (x int, dd a352pd_d, tt a352pd_t, da a352pd_d[]);
PREPARE a352pd_1(a352pd_d) AS SELECT $1 AS v;
PREPARE a352pd_2 AS INSERT INTO a352pd_t1 (x, dd, tt) VALUES ($1, $2, $3);
PREPARE a352pd_3 AS UPDATE a352pd_t1 SET dd = $1 WHERE x = $2;
PREPARE a352pd_4 AS SELECT x FROM a352pd_t1 WHERE dd = $1;
PREPARE a352pd_5(a352pd_d[]) AS SELECT $1 AS a, $1[1] AS b;
PREPARE a352pd_6(a352pd_d, int) AS SELECT $1 + $2 AS a, $1::text AS b;
PREPARE a352pd_7 AS INSERT INTO a352pd_t1 (da) VALUES ($1);
PREPARE a352pd_8(a352pd_t) AS SELECT $1 || 'x' AS a, $1 AS b;
PREPARE a352pd_9(int) AS SELECT $1::a352pd_d AS v;
PREPARE a352pd_10(int) AS SELECT COALESCE(dd, $1) AS v FROM a352pd_t1;
SELECT name, parameter_types, result_types FROM pg_prepared_statements WHERE name LIKE 'a352pd%' ORDER BY name;
EXECUTE a352pd_1(1);
EXECUTE a352pd_1(0);
EXECUTE a352pd_2(1, 2, 'a');
EXECUTE a352pd_2(1, 0, 'a');
EXECUTE a352pd_3(5, 1);
EXECUTE a352pd_3(-5, 1);
EXECUTE a352pd_4(5);
EXECUTE a352pd_5('{1,2}');
EXECUTE a352pd_5('{1,-2}');
EXECUTE a352pd_6(3, 4);
EXECUTE a352pd_6(-3, 4);
EXECUTE a352pd_7('{3}');
EXECUTE a352pd_7('{0}');
EXECUTE a352pd_8('q');
EXECUTE a352pd_9(0);
EXECUTE a352pd_10(7);
SET plan_cache_mode = force_custom_plan;
CREATE TABLE a352pd_c1 AS EXECUTE a352pd_1(1);
CREATE TABLE a352pd_c5 AS EXECUTE a352pd_5('{1,2}');
CREATE TABLE a352pd_c8 AS EXECUTE a352pd_8('q');
SET plan_cache_mode = force_generic_plan;
CREATE TABLE a352pd_g1 AS EXECUTE a352pd_1(1);
CREATE TABLE a352pd_g9 AS EXECUTE a352pd_9(1);
RESET plan_cache_mode;
SELECT c.relname, a.attname, a.atttypid::regtype FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname LIKE 'a352pd\__%' AND c.relname <> 'a352pd_t1' AND a.attnum > 0 ORDER BY 1, a.attnum;
SELECT name, parameter_types, result_types FROM pg_prepared_statements WHERE name LIKE 'a352pd%' ORDER BY name;
SELECT x, dd, tt, da FROM a352pd_t1 ORDER BY x, dd;
DEALLOCATE ALL;
DROP TABLE a352pd_t1, a352pd_c1, a352pd_c5, a352pd_c8, a352pd_g1, a352pd_g9;
DROP DOMAIN a352pd_t;
DROP DOMAIN a352pd_d;
