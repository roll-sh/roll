-- A user-defined `=` whose function is a PL/pgSQL or SQL routine, as EXPLAIN shows it (agent 361): an
-- OpExpr `(a = b)` for a routine that isn't inlined (roll showed the function's call), and the constructs
-- that call it as PostgreSQL 18.6 has them, `a IS DISTINCT FROM b`, `NOT (a IS DISTINCT FROM b)`,
-- `NULLIF(a, b)` (roll showed the NULL rules it writes out around the call). And two literals of the type
-- are compared by the operator; two ROW constructors field by field.
CREATE TYPE a361v_pt AS (x int, y int);
CREATE FUNCTION a361v_same_x(a361v_pt, a361v_pt) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN ($1).x = ($2).x; END $$;
CREATE OPERATOR = (LEFTARG = a361v_pt, RIGHTARG = a361v_pt, FUNCTION = a361v_same_x);
CREATE FUNCTION a361v_mod10(int8, int8) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 % 10 = $2 % 10; END $$;
CREATE OPERATOR === (LEFTARG = int8, RIGHTARG = int8, FUNCTION = a361v_mod10);
CREATE TABLE a361v_t (id int8, p a361v_pt);
INSERT INTO a361v_t SELECT i, ROW(i % 4, i)::a361v_pt FROM generate_series(1, 200) i;
INSERT INTO a361v_t VALUES (0, NULL);
ANALYZE a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM a361v_t WHERE p = ROW(2, 0)::a361v_pt;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM a361v_t WHERE id === 13;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM a361v_t WHERE p IS DISTINCT FROM ROW(2, 0)::a361v_pt;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM a361v_t WHERE p IS NOT DISTINCT FROM ROW(2, 0)::a361v_pt;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM a361v_t WHERE NULLIF(p, ROW(2, 0)::a361v_pt) IS NULL;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a361v_t a JOIN a361v_t b ON a.p IS NOT DISTINCT FROM b.p WHERE a.id < 5;
EXPLAIN (VERBOSE, COSTS OFF) SELECT NULLIF(p, ROW(1, 0)::a361v_pt) FROM a361v_t;
-- Two literals: the operator's; two ROW constructors: their fields'.
SELECT '(1,2)'::a361v_pt IS DISTINCT FROM '(1,3)'::a361v_pt, ROW(1, 2)::a361v_pt IS DISTINCT FROM ROW(1, 3)::a361v_pt;
SELECT '(1,2)'::a361v_pt IS NOT DISTINCT FROM '(1,3)'::a361v_pt, ROW(1, 2)::a361v_pt IS NOT DISTINCT FROM '(1,3)'::a361v_pt;
SELECT count(*) FROM a361v_t WHERE p IS DISTINCT FROM '(2,0)'::a361v_pt;
DROP OPERATOR === (int8, int8);
DROP FUNCTION a361v_mod10(int8, int8);
