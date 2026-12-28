-- What 18.6 evaluates once: a volatile key of a window, a grouping set or an aggregate's ORDER BY / DISTINCT once a row, every equal
-- expression above reading that value; and what a plan run again for another outer row keeps (a function scan, a WITH query, a hashed grouping
-- or set operation, a join's hash table or Materialize) unless something it reads changed. Each count of rows written and values drawn shows it.
CREATE SCHEMA a365once; SET search_path = a365once;
SET client_min_messages = error; SET max_parallel_workers_per_gather = 0;
CREATE SEQUENCE s; CREATE TABLE src (id int, t text); INSERT INTO src SELECT g, chr(96 + g % 3) FROM generate_series(1, 6) g; ANALYZE src;
CREATE FUNCTION nv() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN nextval('s'); END $$; CREATE FUNCTION nt() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN chr(97 + (nextval('s') % 3)::int); END $$;
CREATE FUNCTION r() RETURNS text LANGUAGE sql AS $$ SELECT (nextval('s') - 1) || ' drawn' || left(setval('s', 1, false)::text, 0) $$; SELECT r();
-- grouping keys and the same expression elsewhere
SELECT nv() % 2 AS k, sum(nv() % 2), count(*) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT nv() % 2 AS k, max(nv() % 2 + 10), count(*) FILTER (WHERE nv() % 2 = 1) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT nv() % 2 AS k, array_agg(id ORDER BY nv() % 2, id) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT nt() AS k, count(*), min(nt()) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT nt() COLLATE "C" AS k, count(*), min(nt() COLLATE "C") FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT nv() % 2 AS k, id % 2 AS m, count(*) FROM src GROUP BY ROLLUP (1, 2) ORDER BY 1, 2; SELECT r();
SELECT nv() % 2 AS k, id % 2 AS m, count(*) FROM src GROUP BY CUBE (1, 2) ORDER BY 1, 2; SELECT r();
SELECT nv() % 2 AS k, id % 2 AS m, count(*), sum(nv() % 2) FROM src GROUP BY GROUPING SETS ((1), (2), (1, 2), ()) ORDER BY 1, 2; SELECT r();
SELECT nv() % 2 AS k, t, count(DISTINCT id) FROM src GROUP BY ROLLUP (1, 2) ORDER BY 1, 2; SELECT r();
SET enable_hashagg = off; SELECT nv() % 2 AS k, t, count(*) FROM src GROUP BY ROLLUP (1, 2) ORDER BY 1, 2; SELECT r();
SELECT nv() % 2 AS k, sum(nv() % 2), count(*) FROM src GROUP BY 1 ORDER BY 1; SELECT r(); RESET enable_hashagg;
SELECT nv() % 2 AS k, count(DISTINCT id), string_agg(t, '' ORDER BY t, id) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
-- aggregates with DISTINCT and ORDER BY
SELECT count(DISTINCT nv() % 3) FROM src; SELECT r();
SELECT array_agg(DISTINCT nv() % 4) FROM src; SELECT r();
SELECT array_agg(nv() ORDER BY nv() DESC) FROM src; SELECT r();
SELECT array_agg(nv() % 3 ORDER BY nv() % 3) FROM src; SELECT r();
SELECT array_agg(id ORDER BY nv() DESC) FROM src; SELECT r();
SELECT count(DISTINCT nv() % 3), sum(DISTINCT nextval('s') % 3) FROM src; SELECT r();
SELECT count(DISTINCT nv() % 3), count(DISTINCT id % 2), array_agg(id ORDER BY id DESC) FROM src; SELECT r();
SELECT array_agg(nv() ORDER BY id), array_agg(nv() ORDER BY id DESC) FROM src; SELECT r();
SELECT id % 2 AS g, array_agg(nv() % 4 ORDER BY nv() % 4) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT id % 2 AS g, count(DISTINCT nv() % 2), count(*) FROM src GROUP BY 1 ORDER BY 1; SELECT r();
SELECT string_agg(nt(), ',' ORDER BY nt()) FROM src; SELECT r();
SELECT array_agg(DISTINCT nv() % 3) FILTER (WHERE nv() % 2 = 0) FROM src; SELECT r();
SELECT count(nv()), sum(nv()), max(nv()) FROM src; SELECT r();
-- windows
SELECT id, sum(id) OVER (PARTITION BY nv() % 2), nv() % 2 AS k, (nv() % 2) * 100 AS k100 FROM src ORDER BY id; SELECT r();
SELECT id, sum(nv() % 2) OVER (PARTITION BY nv() % 2) FROM src ORDER BY id; SELECT r();
SELECT id, sum(id) FILTER (WHERE nv() % 2 = 1) OVER (PARTITION BY nv() % 2) FROM src ORDER BY id; SELECT r();
SELECT id, rank() OVER (ORDER BY nv() % 3, id), rank() OVER (PARTITION BY nv() % 2 ORDER BY nv() % 3) FROM src ORDER BY id; SELECT r();
SELECT id, first_value(id) OVER w, last_value(id) OVER w FROM src WINDOW w AS (ORDER BY nv() % 3 DESC, id) ORDER BY nv() % 3 DESC, id; SELECT r();
SELECT id, row_number() OVER (ORDER BY nt() COLLATE "C", id), nt() AS t FROM src ORDER BY id; SELECT r();
SELECT id, sum(id) OVER (ORDER BY nv() RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM src ORDER BY id; SELECT r();
SELECT DISTINCT nv() % 2 AS k, count(*) OVER (PARTITION BY nv() % 2) FROM src ORDER BY 1; SELECT r();
SELECT DISTINCT ON (nv() % 2) count(*) OVER (PARTITION BY nv() % 2) FROM src ORDER BY nv() % 2; SELECT r();
SELECT id, generate_series(1, (nv() % 2)::int) AS g, count(*) OVER (PARTITION BY nv() % 2) FROM src ORDER BY id, g; SELECT r();
SELECT id, sum(count(*)) OVER (PARTITION BY nv() % 2) FROM src GROUP BY id ORDER BY id; SELECT r();
SELECT * FROM (SELECT id, nv() % 2 AS k, sum(id) OVER (PARTITION BY nv() % 2) AS n FROM src) q WHERE k = 1 ORDER BY id; SELECT r();
SELECT id, sum(id) OVER (PARTITION BY (SELECT nv() + src.id * 0) % 2) FROM src ORDER BY id; SELECT r();
SELECT id, sum(id) OVER (PARTITION BY (SELECT nv()) % 2) FROM src ORDER BY id; SELECT r();
CREATE VIEW v AS SELECT id, nv() % 2 AS k, sum(id) OVER (PARTITION BY nv() % 2 ORDER BY id) AS n FROM src; SELECT pg_get_viewdef('v'); SELECT * FROM v ORDER BY id; SELECT r();
-- how it is shown
EXPLAIN (COSTS OFF, VERBOSE) SELECT id, sum(id) OVER (PARTITION BY nv() % 2), nv() % 2 AS k FROM src;
EXPLAIN (COSTS OFF, VERBOSE) SELECT id, rank() OVER (PARTITION BY nv() % 2 ORDER BY nt() DESC) FROM src ORDER BY id;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT nv() % 2 AS k, id % 2 AS m, count(*) FROM src GROUP BY ROLLUP (1, 2); SELECT r();
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id, sum(id) OVER (PARTITION BY nv() % 2) FROM src; SELECT r();
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT o.id, (SELECT sum(x) FROM generate_series(1, nv()) x WHERE o.id > 0) FROM src o; SELECT r();
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv() x) SELECT x FROM c WHERE o.id > 0) FROM src o; SELECT r();
DROP VIEW v; DROP FUNCTION r(), nv(), nt(); DROP TABLE src; DROP SEQUENCE s;
SET client_min_messages = error; SET max_parallel_workers_per_gather = 0; SET jit = off;
CREATE SEQUENCE s; CREATE TABLE src (id int); INSERT INTO src SELECT generate_series(1, 4); CREATE TABLE no (a int); CREATE TABLE inn (k int); INSERT INTO inn VALUES (1), (2), (3); ANALYZE src; ANALYZE inn;
CREATE FUNCTION nv() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN nextval('s'); END $$; CREATE FUNCTION nv(int) RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN nextval('s'); END $$;
CREATE FUNCTION wr(int) RETURNS TABLE (x bigint) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO no VALUES ($1); RETURN QUERY SELECT count(*) FROM no; END $$;
CREATE FUNCTION ws(int) RETURNS SETOF bigint LANGUAGE sql AS $$ INSERT INTO no VALUES ($1); SELECT count(*) FROM no $$;
CREATE FUNCTION stf(int) RETURNS SETOF bigint LANGUAGE plpgsql STABLE AS $$ BEGIN PERFORM nextval('s'); RETURN QUERY SELECT 7::bigint; END $$;
CREATE FUNCTION r() RETURNS text LANGUAGE sql AS $$ WITH d AS (DELETE FROM no RETURNING 1) SELECT (SELECT count(*) FROM d) || ' written, ' || (nextval('s') - 1) || ' drawn' || left(setval('s', 1, false)::text, 0) $$;
SELECT r();
-- function scans
SELECT o.id, (SELECT sum(x) FROM wr(1) WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM ws(1) x WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM wr(o.id)) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM stf(1) x WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM generate_series(1, nv()) x WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM generate_series(1, nextval('s')) x WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT x FROM wr(1) WHERE o.id > 0 LIMIT 1) FROM src o; SELECT r();
SELECT o.id FROM src o WHERE EXISTS (SELECT FROM wr(1) WHERE x > o.id - 3); SELECT r();
SELECT o.id FROM src o WHERE o.id IN (SELECT x FROM wr(1) WHERE o.id > 0); SELECT r();
SELECT o.id, (SELECT string_agg(a || ':' || b, ',') FROM ROWS FROM (wr(1), wr(o.id)) q (a, b)) FROM src o; SELECT r();
SELECT o.id, (SELECT string_agg(a || ':' || n, ',') FROM wr(1) WITH ORDINALITY q (a, n) WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, z.x FROM src o, LATERAL (SELECT x FROM wr(1) WHERE o.id > 0 OFFSET 0) z; SELECT r();
SELECT o.id, z.x FROM src o LEFT JOIN LATERAL (SELECT x + o.id AS x FROM ws(1) x OFFSET 0) z ON true; SELECT r();
SELECT o.id, (SELECT max(x) FROM wr(1), inn WHERE inn.k < o.id) FROM src o; SELECT r();
-- CTEs
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv() x) SELECT x FROM c WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nextval('s') x) SELECT x FROM c WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv() + o.id AS x) SELECT x FROM c) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv() x), d AS MATERIALIZED (SELECT x + nv() AS y FROM c) SELECT x * 100 + y FROM c, d WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv() + o.id * 0 AS x), d AS MATERIALIZED (SELECT x + nv() AS y FROM c) SELECT x * 100 + y FROM c, d) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv(k) x FROM inn) SELECT x FROM c WHERE o.id > 0 LIMIT 1) FROM src o; SELECT r();
SELECT o.id, (WITH c AS MATERIALIZED (SELECT nv(k) x FROM inn) SELECT x FROM c OFFSET o.id - 1 LIMIT 1) FROM src o; SELECT r();
SELECT o.id, (WITH RECURSIVE c (n, x) AS (SELECT 1, nv() UNION ALL SELECT n + 1, nv() FROM c WHERE n < 3) SELECT sum(x) FROM c WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, z.x FROM src o, LATERAL (WITH c AS MATERIALIZED (SELECT nv() x) SELECT x FROM c WHERE o.id > 0 OFFSET 0) z; SELECT r();
WITH g AS MATERIALIZED (SELECT nv() x) SELECT o.id, (SELECT x FROM g WHERE o.id > 0), (WITH c AS MATERIALIZED (SELECT x + nv() AS y FROM g) SELECT y FROM c WHERE o.id > 0) FROM src o; SELECT r();
-- a recursive term
WITH RECURSIVE t (n, x) AS (SELECT 1, 0::bigint UNION ALL SELECT t.n + 1, w.x FROM t, wr(1) w WHERE t.n < 4) SELECT * FROM t; SELECT r();
WITH RECURSIVE t (n, x) AS (SELECT 1, 0::bigint UNION ALL SELECT t.n + 1, w.x FROM t, LATERAL wr(t.n) w WHERE t.n < 4) SELECT * FROM t; SELECT r();
-- hashed grouping, set operations, distinct
SET enable_sort = off;
SELECT o.id, (SELECT sum(n) FROM (SELECT nv(k) % 2 AS g, count(*) AS n FROM inn GROUP BY 1 OFFSET 0) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(g) FROM (SELECT DISTINCT nv(k) AS g FROM inn) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(g) FROM (SELECT nv(k) AS g FROM inn EXCEPT SELECT 1000) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(g) FROM (SELECT nv(k) AS g FROM inn UNION SELECT 1000) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(g) FROM (SELECT nv(k) AS g FROM inn UNION ALL SELECT 1000) q WHERE o.id > 0) FROM src o; SELECT r();
RESET enable_sort; SET enable_hashagg = off;
SELECT o.id, (SELECT sum(n) FROM (SELECT nv(k) % 2 AS g, count(*) AS n FROM inn GROUP BY 1 OFFSET 0) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(g) FROM (SELECT DISTINCT nv(k) AS g FROM inn) q WHERE o.id > 0) FROM src o; SELECT r();
RESET enable_hashagg;
-- joins inside
SET enable_nestloop = off; SET enable_mergejoin = off;
CREATE TABLE lot (k int); INSERT INTO lot SELECT g % 7 FROM generate_series(1, 700) g; ANALYZE lot;
SELECT o.id, (SELECT sum(q.x) FROM lot a JOIN (SELECT k, nv(k) x FROM inn OFFSET 0) q ON a.k = q.k AND a.k + o.id > 0) FROM src o; SELECT r();
RESET ALL; SET search_path = a365once; SET client_min_messages = error; SET max_parallel_workers_per_gather = 0; SET enable_hashjoin = off; SET enable_mergejoin = off;
SELECT o.id, (SELECT count(q.x) FROM lot a JOIN (SELECT k, nv(k) x FROM inn OFFSET 0) q ON a.k < q.k WHERE a.k + o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT count(q.x) FROM lot a LEFT JOIN (SELECT k, nv(k) x FROM inn OFFSET 0) q ON a.k < q.k WHERE a.k + o.id > 0) FROM src o; SELECT r();
RESET ALL; SET search_path = a365once; SET client_min_messages = error; SET max_parallel_workers_per_gather = 0;
-- what is run again
SELECT o.id, (SELECT x FROM (SELECT nv() x OFFSET 0) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM (SELECT nv(k) x FROM inn OFFSET 0) q WHERE o.id > 0) FROM src o; SELECT r();
SELECT o.id, (SELECT sum(x) FROM (SELECT nv(k) x FROM inn ORDER BY 1 LIMIT 2) q WHERE o.id > 0) FROM src o; SELECT r();
-- two levels
SELECT o.id, (SELECT sum((SELECT sum(x) FROM wr(1) WHERE i.k > 0 AND o.id > 0)) FROM inn i) FROM src o; SELECT r();
SELECT o.id, (SELECT sum((SELECT sum(x) FROM wr(o.id) WHERE i.k > 0)) FROM inn i) FROM src o; SELECT r();
-- inside functions
CREATE FUNCTION inq(int) RETURNS bigint LANGUAGE sql AS $$ SELECT sum((SELECT x FROM wr(1) WHERE i.k > 0)) FROM inn i $$; SELECT id, inq(id) FROM src; SELECT r();
CREATE FUNCTION inp(int) RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT sum((SELECT x FROM wr(1) WHERE i.k > 0)) FROM inn i); END $$; SELECT id, inp(id) FROM src; SELECT r();
CREATE FUNCTION fw() RETURNS bigint LANGUAGE sql AS $$ WITH c AS MATERIALIZED (SELECT nextval('s') x) SELECT x FROM c $$; CREATE TABLE t (a int, b bigint);
DO $$ DECLARE q record; o text := ''; BEGIN FOR q IN INSERT INTO t SELECT id FROM src RETURNING a, (SELECT fw()) AS f LOOP o := o || ' ' || q.f; END LOOP; PERFORM set_config('a.o', o, false); END $$; SELECT current_setting('a.o'); SELECT r();
SELECT id, (SELECT fw()) FROM src; SELECT r();
SET client_min_messages = error; DROP SCHEMA a365once CASCADE;
