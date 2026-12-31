-- What RETURNING computes has the collation it derives, as a SELECT's column has: in a WITH, for PL/pgSQL's records and for a function.
CREATE DATABASE locale_ret TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_ret
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE t (k int, n text, c text COLLATE "C", i text COLLATE ci);
INSERT INTO t VALUES (1, 'a', 'a', 'a'), (2, 'B', 'B', 'B');
WITH u AS (UPDATE t SET n = n RETURNING lower(c) || 'x' AS l, upper(c) AS p, i || '' AS i, n || '' AS n) SELECT string_agg(p, ' ' ORDER BY l), bool_or(l < 'B'), count(*) FILTER (WHERE i IN ('A', 'b')), string_agg(n, ' ' ORDER BY n) FROM u;
WITH u AS (INSERT INTO t VALUES (3, 'q', 'a', 'a') RETURNING coalesce(c, 'z') AS c, n COLLATE "C" AS n, i || 'x' AS i) SELECT c < 'B', n < 'R', i = 'AX' FROM u;
WITH u AS (UPDATE t SET c = 'b' WHERE k = 3 RETURNING old.c || '' AS o, new.c || '' AS n, new.i || '' AS i) SELECT o < 'B', n < 'C', i = 'A' FROM u;
WITH u AS (DELETE FROM t WHERE k = 3 RETURNING lower(c) AS c, i || '' AS i) SELECT c < 'C', i = 'A' FROM u;
WITH u AS (MERGE INTO t USING (VALUES (1)) v(x) ON k = x WHEN MATCHED THEN UPDATE SET n = n RETURNING merge_action() AS a, lower(c) AS c) SELECT a, c < 'B' FROM u;
CREATE FUNCTION r() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN UPDATE t SET n = n WHERE k = 1 RETURNING lower(c) AS c, i || '' AS i INTO r; RETURN concat(r.c < 'B', r.i = 'A'); END $$;
SELECT r();
WITH u AS (UPDATE t SET n = n RETURNING c || i AS x) SELECT count(*) FROM u;
WITH u AS (UPDATE t SET n = n RETURNING c || i AS x) SELECT count(*) FROM u WHERE x < 'B';
