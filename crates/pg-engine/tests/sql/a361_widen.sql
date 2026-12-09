-- A number cast to a wider type that holds every value of its own (agent 361): smallint to integer and bigint,
-- integer to bigint, smallint to real and double precision, integer to double precision, real to double
-- precision (i2toi4, int28, int48, i2tof, i2tod, i4tod, ftod). The executor takes these without the walk through
-- the casts (types/cast.rs `widened`); each pair at its type's limits, zero, NULL and, for real, its special
-- values, read from a table so the cast is made a row. The narrowing and rounding casts beside them keep their
-- range checks and their rounding.
CREATE TABLE a361w_t (k int, s smallint, i int, r real);
INSERT INTO a361w_t VALUES
  (1, -32768, -2147483648, '-3.4028235e38'),
  (2, 32767, 2147483647, '3.4028235e38'),
  (3, 0, 0, '0'),
  (4, -1, -1, '-0'),
  (5, 1, 1, '1e-45'),
  (6, NULL, NULL, NULL),
  (7, 12345, 16777217, 'NaN'),
  (8, -12345, -16777217, 'Infinity'),
  (9, 7, 123456789, '-Infinity'),
  (10, 255, 2147483646, '0.1'),
  (11, 100, 99, '1.17549435e-38');
ANALYZE a361w_t;
SET max_parallel_workers_per_gather = 0;
-- Every pair.
SELECT k, s::int4 AS s4, s::int8 AS s8, i::int8 AS i8 FROM a361w_t ORDER BY k;
SELECT k, s::float4 AS sf4, s::float8 AS sf8, i::float8 AS if8, r::float8 AS rf8 FROM a361w_t ORDER BY k;
SELECT k, pg_typeof(s::int4), pg_typeof(s::int8), pg_typeof(i::int8), pg_typeof(s::float4), pg_typeof(s::float8), pg_typeof(i::float8), pg_typeof(r::float8) FROM a361w_t WHERE k IN (1, 6) ORDER BY k;
-- One over another, and under arithmetic that would overflow the narrower type.
SELECT k, s::int4::int8::float8 AS s3, s::float4::float8 AS sff, i::int8 * 4 AS i4x, s::int4 * 60000 AS s60k, i::float8 / 3 AS third FROM a361w_t ORDER BY k;
-- As an aggregate's argument, a grouping key, a filter and a sort key.
SELECT sum(s::int4), sum(s::int8), sum(i::int8), sum(s::float8), sum(i::float8), count(r::float8), count(*) FROM a361w_t;
SELECT max(r::float8), min(r::float8), sum(r::float8) FROM a361w_t WHERE k IN (2, 3, 5, 10, 11);
SELECT (s::int8) % 2 AS g, count(*), sum(i::int8) FROM a361w_t GROUP BY 1 ORDER BY 1;
SELECT k FROM a361w_t WHERE i::int8 > 2147483646 OR s::float8 < -32767.5 OR r::float8 = 0.10000000149011612 ORDER BY k;
SELECT k, r::float8 FROM a361w_t ORDER BY r::float8, k;
SELECT k, r::float8 = r AS same, r::float8 = 0.1 AS tenth, r::float8 IS NULL AS n FROM a361w_t WHERE k IN (4, 6, 7, 10) ORDER BY k;
-- A join on the widened value.
CREATE TABLE a361w_b (i8 bigint, f8 float8);
INSERT INTO a361w_b VALUES (-2147483648, -32768), (2147483647, 32767), (2147483648, 0.1), (0, 0), (NULL, NULL), (16777217, 16777217);
ANALYZE a361w_b;
SELECT t.k, b.i8 FROM a361w_t t JOIN a361w_b b ON t.i::int8 = b.i8 ORDER BY t.k;
SELECT t.k, b.f8 FROM a361w_t t JOIN a361w_b b ON t.s::float8 = b.f8 ORDER BY t.k, b.f8;
SELECT t.k, b.f8 FROM a361w_t t JOIN a361w_b b ON t.i::float8 = b.f8 ORDER BY t.k;
SELECT t.k FROM a361w_t t JOIN a361w_b b ON t.r::float8 = b.f8 ORDER BY t.k;
-- With parallel workers.
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT sum(s::int8), sum(i::int8), sum(i::float8), sum(s::float4) FROM a361w_t;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
SET max_parallel_workers_per_gather = 0;
-- A statement's parameters and a function's arguments.
PREPARE a361w_p(smallint, int, real) AS SELECT $1::int4, $1::int8, $2::int8, $1::float4, $1::float8, $2::float8, $3::float8;
EXECUTE a361w_p(-32768, 2147483647, '3.4028235e38');
EXECUTE a361w_p(32767, -2147483648, '1e-45');
EXECUTE a361w_p(NULL, NULL, NULL);
DEALLOCATE a361w_p;
CREATE FUNCTION a361w_f(x smallint, y int, z real) RETURNS TABLE (a bigint, b float8, c float8) LANGUAGE plpgsql AS $$
BEGIN
  a := x; b := y; c := z;
  RETURN NEXT;
  a := x::int4::int8 + y::int8; b := y::float8 + x::float8; c := z::float8 * 2;
  RETURN NEXT;
END $$;
SELECT * FROM a361w_f(32767::smallint, 2147483647, '3.4028235e38'::real);
DROP FUNCTION a361w_f(smallint, int, real);
-- Domains over the types: the domain's value widens as its base type's, and a value cast to a domain is checked.
CREATE DOMAIN a361w_ds AS smallint CHECK (VALUE <> 255);
CREATE DOMAIN a361w_dr AS real;
CREATE TABLE a361w_d (k int, ds a361w_ds, dr a361w_dr);
INSERT INTO a361w_d SELECT k, s, r FROM a361w_t WHERE k <> 10;
SELECT k, ds::int4, ds::int8, ds::float8, dr::float8, pg_typeof(ds::int8), pg_typeof(dr::float8) FROM a361w_d ORDER BY k;
SELECT s::a361w_ds::int8 FROM a361w_t WHERE k = 10;
-- The casts beside these: narrowing is range checked, the rounding ones round.
SELECT k, i::float4 AS if4, i::int8::float4 AS i8f4, i::int8::float8 AS i8f8, i::numeric AS n FROM a361w_t WHERE k IN (2, 7, 8) ORDER BY k;
SELECT k, i::int8::int4 AS back, s::int8::int2 AS sback, r::float8::float4 AS rback FROM a361w_t ORDER BY k;
SELECT i::int2 FROM a361w_t WHERE k = 3;
SELECT i::int2 FROM a361w_t WHERE k = 2;
SELECT (i::int8 + 1)::int4 FROM a361w_t WHERE k = 2;
SELECT (r::float8 * 10)::float4 FROM a361w_t WHERE k = 2;
SELECT r::float8::int8 FROM a361w_t WHERE k = 7;
SELECT 9007199254740993::int8::float8, 16777217::int4::float4;
RESET max_parallel_workers_per_gather;
DROP TABLE a361w_d;
DROP DOMAIN a361w_ds;
DROP DOMAIN a361w_dr;
DROP TABLE a361w_t, a361w_b;
