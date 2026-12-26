-- A view's (and a materialized view's) column is of the domain its query gives it, as a subquery's is: pg_typeof
-- shows it, CREATE TABLE AS and a view over the view keep it (they read as the base type). And a system view that
-- a constant false ON keeps from being read is shown by its definition (pg_regress join.sql's dummy Result over
-- information_schema.column_udt_usage).
CREATE DOMAIN a361w_d AS int;
CREATE TABLE a361w_t (x int, n name, dd a361w_d);
INSERT INTO a361w_t VALUES (1, 'a', 2);
CREATE VIEW a361w_v AS SELECT 1::a361w_d AS a, x::a361w_d AS b, (n)::information_schema.sql_identifier AS c, dd, ARRAY[x::a361w_d] AS e FROM a361w_t;
CREATE MATERIALIZED VIEW a361w_m AS SELECT 1::a361w_d AS a, x::a361w_d AS b, dd FROM a361w_t;
SELECT pg_typeof(a), pg_typeof(b), pg_typeof(c), pg_typeof(dd), pg_typeof(e) FROM a361w_v;
SELECT pg_typeof(a), pg_typeof(b), pg_typeof(dd) FROM a361w_m;
SELECT pg_typeof(a + 1), pg_typeof(coalesce(a, 2)), pg_typeof(ARRAY[a]), pg_typeof(CASE WHEN true THEN a END) FROM a361w_v;
SELECT pg_typeof(v.a), pg_typeof((v).a) FROM a361w_v v;
SELECT pg_typeof(a) FROM (SELECT * FROM a361w_v) s;
SELECT pg_typeof(a) FROM a361w_v UNION ALL SELECT pg_typeof(a) FROM a361w_m;
CREATE TABLE a361w_c AS SELECT a, b, c, dd, e FROM a361w_v;
CREATE TABLE a361w_c2 AS SELECT * FROM a361w_m;
SELECT attrelid::regclass, attname, atttypid::regtype FROM pg_attribute WHERE attrelid IN ('a361w_c'::regclass, 'a361w_c2'::regclass) AND attnum > 0 ORDER BY 1, attnum;
CREATE VIEW a361w_vv AS SELECT a, c, e FROM a361w_v;
SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 'a361w_vv'::regclass AND attnum > 0 ORDER BY attnum;
SELECT pg_typeof(a), pg_typeof(e) FROM a361w_vv;
SELECT pg_typeof(catalog_name), pg_typeof(schema_name) FROM information_schema.schemata LIMIT 1;
SELECT pg_typeof(role_name) FROM information_schema.enabled_roles LIMIT 1;
EXPLAIN (VERBOSE, COSTS OFF) SELECT table_catalog, table_name FROM a361w_t t1 INNER JOIN (a361w_t t2 LEFT JOIN information_schema.column_udt_usage ON NULL) ON NULL;
SELECT t.x, u.table_name FROM a361w_t t LEFT JOIN information_schema.column_udt_usage u ON false;
SELECT pg_typeof(u.table_name), count(*) FROM a361w_t t RIGHT JOIN information_schema.column_udt_usage u ON NULL WHERE u.table_name = 'a361w_t' GROUP BY 1;
DROP TABLE a361w_t CASCADE;
DROP TABLE a361w_c, a361w_c2;
DROP DOMAIN a361w_d;
