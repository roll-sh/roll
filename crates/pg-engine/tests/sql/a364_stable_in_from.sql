-- a stable expression in a FROM item of one row isn't a constant of the plan
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT current_schema() AS x) z;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x || '!' FROM (SELECT current_schema() AS x) z;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT current_schema() AS x) z WHERE x = 'o';
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT 1 AS a) z WHERE current_schema() = 'o';
EXPLAIN (VERBOSE, COSTS OFF) SELECT max(x) FROM (SELECT current_schema() AS x) z;
EXPLAIN (VERBOSE, COSTS OFF) SELECT max(x::text) FROM (SELECT 1 AS x) z;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (VALUES (current_schema())) v;
SELECT x || '!' FROM (SELECT current_schema() AS x) z;
SELECT * FROM (SELECT current_schema() AS x) z WHERE x = 'o';
SELECT count(*), max(x) FROM (SELECT current_schema() AS x) z WHERE x = 'public';
SELECT * FROM (SELECT 1 AS a) z WHERE current_schema() = 'public';
