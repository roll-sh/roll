-- A WITH read by both sides of a join: when its query fails, the statement does. (A hash join whose inner side failed took its outer side, the same WITH, for one without rows: a count of 0, nothing inserted, and every row deleted by a NOT IN.)
CREATE SCHEMA a365_wf; SET search_path = a365_wf; SET client_min_messages = notice;
CREATE TABLE five AS SELECT g i FROM generate_series(1,5) g; ANALYZE five; CREATE TABLE o (x int);
CREATE FUNCTION three(int) RETURNS int LANGUAGE plpgsql AS $$BEGIN IF $1 = 3 THEN RAISE EXCEPTION 'three'; END IF; RETURN $1; END$$; CREATE FUNCTION threes() RETURNS SETOF int LANGUAGE sql AS $$SELECT three(i) FROM five$$;
WITH q AS (SELECT DISTINCT 6 / (i - 3) x FROM five) SELECT count(*) FROM q a JOIN q b USING (x);
WITH q AS (SELECT 6 / (i - 3) x, count(*) c FROM five GROUP BY 1) SELECT a.x, b.c FROM q a JOIN q b ON a.x = b.x;
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) INSERT INTO o SELECT a.x FROM q a JOIN q b USING (x); SELECT count(*) FROM o;
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) DELETE FROM five WHERE i NOT IN (SELECT a.x FROM q a JOIN q b USING (x)); SELECT count(*) FROM five;
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) UPDATE five SET i = i + 10 WHERE NOT EXISTS (SELECT 1 FROM q a JOIN q b USING (x) WHERE a.x = i); SELECT sum(i) FROM five;
WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT * FROM q a LEFT JOIN q b USING (x); WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT * FROM q a FULL JOIN q b USING (x); WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT * FROM q a WHERE x IN (SELECT x FROM q); WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five) SELECT * FROM q a WHERE NOT EXISTS (SELECT 1 FROM q b WHERE b.x = a.x);
WITH q AS MATERIALIZED (SELECT * FROM threes() x) SELECT count(*) FROM q a JOIN q b USING (x); WITH q AS MATERIALIZED (SELECT three(i) x FROM five) SELECT (SELECT count(*) FROM q), (SELECT max(x) FROM q); WITH q AS MATERIALIZED (SELECT DISTINCT three(i) x FROM five), r AS (SELECT a.x FROM q a JOIN q b USING (x)) SELECT count(*) FROM r a JOIN r b USING (x);
WITH q AS (INSERT INTO o SELECT three(i) FROM five RETURNING x) SELECT count(*) FROM q a JOIN q b USING (x); SELECT count(*) FROM o; WITH RECURSIVE q AS (SELECT 1 x UNION SELECT three(x + 1) FROM q WHERE x < 5) SELECT count(*) FROM q a JOIN q b USING (x);
-- The side that is hashed has no rows, and the other starts later than that is done: it isn't computed.
SELECT count(*) FROM (SELECT i x FROM five WHERE i > 9) a JOIN (SELECT DISTINCT 6 / (i - 3) x FROM five) b USING (x);
-- A timeout ends the statement wherever it comes.
SET statement_timeout = '200ms'; WITH q AS MATERIALIZED (SELECT DISTINCT i + length(pg_sleep(1)::text) x FROM five) SELECT count(*) FROM q a JOIN q b USING (x); WITH q AS MATERIALIZED (SELECT DISTINCT i + length(pg_sleep(1)::text) x FROM five) DELETE FROM five WHERE i NOT IN (SELECT a.x FROM q a JOIN q b USING (x)); RESET statement_timeout; SELECT count(*) FROM five;
-- Caught, the next one runs.
DO $$DECLARE n int; BEGIN FOR k IN 2..4 LOOP BEGIN WITH q AS MATERIALIZED (SELECT DISTINCT 6 / (i - k) x FROM five) SELECT count(*) INTO n FROM q a JOIN q b USING (x); RAISE NOTICE '% %', k, n; EXCEPTION WHEN division_by_zero THEN RAISE NOTICE '% failed', k; END; END LOOP; WITH q AS MATERIALIZED (SELECT DISTINCT 6 / (i - 9) x FROM five) SELECT count(*) INTO n FROM q a JOIN q b USING (x); RAISE NOTICE '%', n; END$$;
SET client_min_messages = error; DROP SCHEMA a365_wf CASCADE;
