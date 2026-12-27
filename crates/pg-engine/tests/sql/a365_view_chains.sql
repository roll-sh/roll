-- Views over views, each with the one below in a sub-select, a join, a set operation or a grouping: planned in time and memory that don't double with each. (Twenty IN sub-selects of one another took all the memory there was.)
CREATE SCHEMA a365_vc; SET search_path = a365_vc; SET client_min_messages = warning;
CREATE TABLE a (k int, j int); INSERT INTO a SELECT g, g % 3 FROM generate_series(1, 5) g; ANALYZE a;
CREATE FUNCTION chain(name text, body text, n int) RETURNS void LANGUAGE plpgsql AS $$ BEGIN
 EXECUTE format('CREATE VIEW %s0 AS SELECT k, j FROM a', name);
 FOR i IN 1..n LOOP EXECUTE format('CREATE VIEW %s%s AS %s', name, i, replace(body, 'below', name || i - 1)); END LOOP; END $$;
SET statement_timeout = '60s';
SELECT chain('ins', 'SELECT k, j FROM a WHERE k IN (SELECT k FROM below)', 24); SELECT * FROM ins24 ORDER BY k;
SELECT chain('anys', 'SELECT k, j FROM a WHERE k = ANY (SELECT k FROM below) AND j IN (SELECT j FROM a b)', 20); SELECT * FROM anys20 ORDER BY k;
SELECT chain('ex', 'SELECT k, j FROM a WHERE EXISTS (SELECT 1 FROM below x WHERE x.k = a.k)', 20); SELECT * FROM ex20 ORDER BY k;
SELECT chain('joins', 'SELECT a.k, x.j FROM a JOIN below x ON x.k = a.k', 14); SELECT * FROM joins14 ORDER BY k;
SELECT chain('sames', 'SELECT k, j FROM a INTERSECT SELECT k, j FROM below', 16); SELECT * FROM sames16 ORDER BY k;
SELECT chain('groups', 'SELECT a.k, max(x.j) AS j FROM a JOIN below x ON x.k = a.k GROUP BY a.k', 9); SELECT * FROM groups9 ORDER BY k;
-- The plans of a few levels.
EXPLAIN (COSTS OFF) SELECT * FROM sames3; EXPLAIN (COSTS OFF) SELECT * FROM joins4 ORDER BY k;
SET client_min_messages = error; DROP SCHEMA a365_vc CASCADE;
