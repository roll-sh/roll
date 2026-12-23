-- Two functions, operators, types or aggregates of one name are told apart by what they are,
-- wherever one expression is looked for in another.
CREATE SCHEMA s50a;
CREATE SCHEMA s50b;
CREATE FUNCTION s50a.f(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN i + 100; END$$;
CREATE FUNCTION s50b.f(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN -i; END$$;
CREATE FUNCTION s50a.eq(a int, b int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN a = b; END$$;
CREATE FUNCTION s50b.eq(a int, b int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$BEGIN RETURN a % 2 = b % 2; END$$;
CREATE OPERATOR s50a.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = s50a.eq);
CREATE OPERATOR s50b.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = s50b.eq);
CREATE DOMAIN s50a.d AS int CHECK (VALUE < 100);
CREATE DOMAIN s50b.d AS int CHECK (VALUE < 3);
CREATE TYPE s50a.e AS ENUM ('a', 'b', 'c');
CREATE TYPE s50b.e AS ENUM ('c', 'b', 'a');
CREATE FUNCTION s50a.sum2(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + b';
CREATE FUNCTION s50b.sum2(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a - b';
CREATE AGGREGATE s50a.g(int) (SFUNC = s50a.sum2, STYPE = int, INITCOND = '0');
CREATE AGGREGATE s50b.g(int) (SFUNC = s50b.sum2, STYPE = int, INITCOND = '0');
CREATE TABLE t50 (i int, a int[], s text, js jsonb);
INSERT INTO t50 SELECT g, ARRAY[g, g+1], 'abc' || g, jsonb_build_object('a', g * 11) FROM generate_series(1,4) g;
ANALYZE t50;
SELECT s50a.f(i), s50b.f(i), count(*) FROM t50 GROUP BY s50a.f(i), s50b.f(i) ORDER BY 1;
SELECT s50b.f(i) FROM t50 GROUP BY s50a.f(i);
SELECT s50a.f(i) FROM t50 ORDER BY s50b.f(i);
SELECT DISTINCT ON (s50a.f(i)) i FROM t50 ORDER BY s50b.f(i), i;
SELECT i, rank() OVER (ORDER BY s50a.f(i)), rank() OVER (ORDER BY s50b.f(i)) FROM t50 ORDER BY i;
SELECT s50a.g(i), s50b.g(i) FROM t50;
SELECT i OPERATOR(s50a.===) 3, i OPERATOR(s50b.===) 3, count(*) FROM t50 GROUP BY 1, 2 ORDER BY 1, 2;
SELECT i::s50a.d::int, i::s50b.d::int FROM t50 GROUP BY i::s50a.d::int, i::s50b.d::int;
SELECT substr('abc', i%3+1, 1)::s50a.e AS x, substr('abc', i%3+1, 1)::s50b.e AS y, count(*) FROM t50 GROUP BY 1, 2 ORDER BY 2;
-- Called another way, or for another result.
SELECT concat(VARIADIC a), concat(a), count(*) FROM t50 GROUP BY concat(VARIADIC a), concat(a) ORDER BY 1;
SELECT json_value(js, '$.a' RETURNING varchar(1)) AS x, json_value(js, '$.a' RETURNING varchar(2)) AS y FROM t50
GROUP BY json_value(js, '$.a' RETURNING varchar(1)), json_value(js, '$.a' RETURNING varchar(2)) ORDER BY 1;
SELECT ARRAY[]::int[] AS x, ARRAY[]::text[] AS y, count(*) FROM t50 GROUP BY 1, 2;
-- An index, a partial index and partitions on one aren't the other's.
CREATE TABLE x50 AS SELECT i FROM t50, generate_series(1,50);
CREATE INDEX ON x50 (s50a.f(i));
CREATE INDEX ON x50 (i) WHERE s50a.f(i) > 0;
ANALYZE x50;
SET enable_seqscan = off;
SELECT count(*) FROM x50 WHERE s50a.f(i) = 102;
SELECT count(*) FROM x50 WHERE s50b.f(i) = -2;
SELECT count(*) FROM x50 WHERE i > 0 AND s50b.f(i) > 0;
RESET enable_seqscan;
CREATE TABLE p50 (i int) PARTITION BY LIST (s50a.f(i));
CREATE TABLE p50a PARTITION OF p50 FOR VALUES IN (102);
CREATE TABLE p50d PARTITION OF p50 DEFAULT;
INSERT INTO p50 SELECT i FROM t50;
SELECT i FROM p50 WHERE s50b.f(i) = -2;
DROP TABLE p50, x50, t50;
SET client_min_messages = warning;
DROP SCHEMA s50a, s50b CASCADE;
