-- A loop's rows are made ahead of being asked for only where nothing can tell: not where a domain's CHECK, a user's aggregate, a type's or a
-- function's code runs, which sees, or does, something between two rows.
CREATE SCHEMA a365_la; SET search_path = a365_la;
CREATE TABLE src AS SELECT g AS k, g % 5 AS m FROM generate_series(1, 20) g; ANALYZE src; CREATE TABLE lim(n int); INSERT INTO lim VALUES (1); CREATE TABLE audit(i int);
CREATE FUNCTION okk(x int) RETURNS bool LANGUAGE plpgsql AS $$BEGIN RETURN x <= (SELECT n FROM lim); END$$;
CREATE DOMAIN d AS int CHECK (okk(VALUE)); CREATE TYPE cd AS (a d, b int); CREATE DOMAIN dd AS int CHECK (VALUE > 0);
CREATE FUNCTION sf(a int, b int) RETURNS int LANGUAGE plpgsql AS $$BEGIN INSERT INTO audit VALUES (b); RETURN b; END$$; CREATE AGGREGATE ag(int)(SFUNC = sf, STYPE = int, INITCOND = '0');
CREATE FUNCTION st(k int) RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RETURN k + (SELECT n FROM lim); END$$;
CREATE FUNCTION cn(k int) RETURNS text LANGUAGE sql STABLE AS $$SELECT current_setting('a365.x') || k$$; SET a365.x = 'a';
CREATE FUNCTION lp(q text) RETURNS text LANGUAGE plpgsql AS $$DECLARE r record; o text; c int := 0; BEGIN UPDATE lim SET n = 1; TRUNCATE audit;
 FOR r IN EXECUTE q LOOP c := c + 1; UPDATE lim SET n = n + 1; PERFORM set_config('a365.x', 'x' || c, false); o := concat_ws(' ', o, r::text); EXIT WHEN c = 6; END LOOP; RETURN concat(o, ' | ', (SELECT count(*) FROM audit)); END$$;
SELECT lp('SELECT k::d a FROM src WHERE k < 8');
SELECT lp('SELECT ARRAY[k]::d[] a FROM src WHERE k < 8');
SELECT lp('SELECT ROW(k, 1)::cd a FROM src WHERE k < 8');
SELECT lp('SELECT k::dd a FROM src WHERE k < 8');
SET enable_hashagg = off; SELECT lp('SELECT k, sum(m) a FROM src GROUP BY k'); RESET enable_hashagg;
SELECT lp('SELECT st(k) FROM src'); SELECT lp('SELECT cn(k) FROM src'); SELECT lp('SELECT k + 1 FROM src ORDER BY k DESC'); SELECT lp('SELECT k FROM src WHERE st(k) > 3');
SELECT lp('WITH w AS (SELECT st(k) s FROM src) SELECT s FROM w'); SELECT lp('SELECT k, (SELECT n FROM lim) FROM src'); SELECT lp('SELECT (SELECT n + k FROM lim) FROM src');
DO $$DECLARE c NO SCROLL CURSOR FOR SELECT k::d a FROM src WHERE k < 8; o text; BEGIN UPDATE lim SET n = 1; FOR r IN c LOOP UPDATE lim SET n = n + 1; o := concat_ws(' ', o, r.a); END LOOP; RAISE NOTICE 'domain: %', o; END$$;
DO $$DECLARE c NO SCROLL CURSOR FOR SELECT k, ag(k) a FROM src GROUP BY k; BEGIN TRUNCATE audit; FOR r IN c LOOP EXIT WHEN r.k = 5; END LOOP; RAISE NOTICE 'aggregate: %', (SELECT count(*) > 0 FROM audit); END$$;
