-- A column's static type over a reordered join (a LATERAL subquery that keeps its own level, a
-- function scan's composite), a function scan's composite fields' domains, prepared statements'
-- result types naming a domain, and constants of a domain without constraints in a plan.
CREATE DOMAIN a352st_d AS int CHECK (VALUE > 0);
CREATE DOMAIN a352st_d0 AS int;
CREATE TYPE a352st_ct AS (f a352st_d, g varchar(5), h a352st_d[]);
CREATE TABLE a352st_t (x int PRIMARY KEY, s text, y int, dd a352st_d);
INSERT INTO a352st_t SELECT g, g::text, g, g FROM generate_series(1, 2000) g;
ANALYZE a352st_t;
SELECT pg_typeof(a), pg_typeof(a + 0), pg_typeof(l.a) FROM a352st_t t, a352st_t t2, LATERAL (SELECT t.x AS a OFFSET 0) l WHERE t.x = 1 AND t2.x = 1;
SELECT pg_typeof(a) FROM a352st_t t, a352st_t t2, LATERAL (SELECT t2.s AS a LIMIT 1) l WHERE t.x = 1 AND t2.x = 1;
SELECT pg_typeof(a), pg_typeof(b) FROM a352st_t t, generate_series(1, 2) g, LATERAL (SELECT g AS a, t.dd AS b OFFSET 0) l WHERE t.x = 1;
SELECT pg_typeof(a) FROM a352st_t t, a352st_t t2, LATERAL (SELECT t3.y AS a FROM a352st_t t3 WHERE t3.x = t.x OFFSET 0) l WHERE t.x = 1 AND t2.x = 1;
SELECT pg_typeof(f), pg_typeof(g), pg_typeof(h) FROM a352st_t t, json_populate_record(NULL::a352st_ct, '{"f": 5}') j WHERE t.x = 1;
SELECT pg_typeof(f), pg_typeof(g), pg_typeof(h) FROM json_populate_record(NULL::a352st_ct, '{"f": 5}') j;
CREATE TABLE a352st_s (x int, s text);
INSERT INTO a352st_s VALUES (1, 'a');
SELECT pg_typeof(a), pg_typeof(a + 0), pg_typeof(l.a) FROM a352st_s t, a352st_s t2, LATERAL (SELECT t.x AS a OFFSET 0) l;
SELECT pg_typeof(a) FROM a352st_s t, a352st_s t2, LATERAL (SELECT t2.s AS a LIMIT 1) l;
SELECT pg_typeof(a), pg_typeof(b) FROM a352st_s t, generate_series(1, 2) g, LATERAL (SELECT g AS a, t.x AS b OFFSET 0) l;
SELECT pg_typeof(g), pg_typeof(j.f) FROM a352st_s t, json_populate_record(NULL::a352st_ct, '{"f": 5, "g": "x"}') j;
DROP TABLE a352st_s;
SELECT pg_typeof(j.f), ordinality FROM a352st_t t, LATERAL json_populate_record(NULL::a352st_ct, '{"f": 5}') WITH ORDINALITY j WHERE t.x = 1;
PREPARE a352st_p1 AS SELECT x, dd FROM a352st_t WHERE x = $1;
PREPARE a352st_p2 AS INSERT INTO a352st_t (x) VALUES ($1) RETURNING *;
PREPARE a352st_p3 AS SELECT ARRAY[dd]::a352st_d[] AS a, dd::int AS b FROM a352st_t;
SELECT name, parameter_types, result_types FROM pg_prepared_statements WHERE name LIKE 'a352st%' ORDER BY name;
EXECUTE a352st_p1(1);
EXECUTE a352st_p1(2);
SELECT name, parameter_types, result_types FROM pg_prepared_statements WHERE name LIKE 'a352st%' ORDER BY name;
DEALLOCATE a352st_p1; DEALLOCATE a352st_p2; DEALLOCATE a352st_p3;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ARRAY[1, y]::a352st_d0[], ARRAY[1, NULL]::a352st_d0[], ARRAY[ARRAY[1, 2], ARRAY[3, 4]]::a352st_d0[], ARRAY[ARRAY[1, y]]::a352st_d[] FROM a352st_t WHERE x = 1;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM a352st_t WHERE x = ANY (ARRAY[1, y]::a352st_d0[]);
SELECT ARRAY[1, y]::a352st_d0[], ARRAY[ARRAY[1, y]]::a352st_d[] FROM a352st_t WHERE x = 3;
DROP TABLE a352st_t; DROP TYPE a352st_ct; DROP DOMAIN a352st_d0; DROP DOMAIN a352st_d;
