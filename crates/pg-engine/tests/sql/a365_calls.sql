-- How often a user function runs, and how many different values the rows get: by its volatility, language and arguments, the place of the call, and what runs the statement. A call is run for each row it is evaluated for, whatever its arguments read: inside a function (whose variables are an outer row to its statements) a VOLATILE one ran once for all rows, and stored one id in all of them.
CREATE SCHEMA a365calls; SET search_path = a365calls; SET client_min_messages = error;
CREATE SEQUENCE n; CREATE TABLE src (a int); CREATE TABLE dst (a int, b int); CREATE TABLE places (id int, place text, stmt text);
-- p: PL/pgSQL, q: SQL (inlined where it can be), d: SQL, SECURITY DEFINER; v, s, i: how volatile it says it is.
DO $$ DECLARE l text; v text; BEGIN FOREACH v IN ARRAY '{VOLATILE,STABLE,IMMUTABLE}'::text[] LOOP
EXECUTE format('CREATE FUNCTION p%1$s() RETURNS int LANGUAGE plpgsql %2$s AS ''BEGIN RETURN nextval(''''a365calls.n''''); END''; CREATE FUNCTION p%1$s(int) RETURNS int LANGUAGE plpgsql %2$s AS ''BEGIN RETURN nextval(''''a365calls.n'''') + 0 * $1; END''', lower(left(v, 1)), v);
EXECUTE format('CREATE FUNCTION q%1$s() RETURNS int LANGUAGE sql %2$s AS ''SELECT nextval(''''a365calls.n'''')::int''; CREATE FUNCTION q%1$s(int) RETURNS int LANGUAGE sql %2$s AS ''SELECT nextval(''''a365calls.n'''')::int + 0 * $1''', lower(left(v, 1)), v);
EXECUTE format('CREATE FUNCTION d%1$s() RETURNS int LANGUAGE sql %2$s SECURITY DEFINER AS ''SELECT nextval(''''a365calls.n'''')::int''; CREATE FUNCTION d%1$s(int) RETURNS int LANGUAGE sql %2$s SECURITY DEFINER AS ''SELECT nextval(''''a365calls.n'''')::int + 0 * $1''', lower(left(v, 1)), v); END LOOP; END $$;
CREATE TABLE def (a int, b int DEFAULT pv()); CREATE TABLE def7 (a int, b int DEFAULT pv(7)); CREATE TABLE defq (a int, b int DEFAULT qv()); CREATE TABLE defd (a int, b int DEFAULT dv(7)); CREATE TABLE chk (a int CHECK (pv(7) > 0), b int CHECK (ps(7) > 0)); CREATE TABLE trg (a int, b int); CREATE TABLE gen (a int, b int GENERATED ALWAYS AS (pi(a)) STORED);
CREATE FUNCTION noop() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; CREATE TRIGGER z BEFORE INSERT ON trg FOR EACH ROW WHEN (pv(7) > 0) EXECUTE FUNCTION noop();
CREATE FUNCTION reset() RETURNS void LANGUAGE sql AS 'DELETE FROM a365calls.src; INSERT INTO a365calls.src VALUES (1), (2), (3), (4); DELETE FROM a365calls.dst; INSERT INTO a365calls.dst VALUES (1, 0), (2, 0), (3, 0); SELECT setval(''a365calls.n'', 1, false)';
-- (Runs of the function / different values in dst.)
CREATE FUNCTION got() RETURNS text LANGUAGE sql AS 'SELECT nextval(''a365calls.n'') - 1 || ''/'' || (SELECT count(DISTINCT b) FROM a365calls.dst WHERE b <> 0)';
-- `stmt` as `how` runs it: X in it is the function's own parameter or variable, or a parameter of the statement.
CREATE FUNCTION tried(how text, stmt text) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE body text := replace(stmt, 'X', 'vx');
BEGIN
  PERFORM a365calls.reset();
  CASE how
    WHEN 'execute' THEN EXECUTE replace(stmt, 'X', '7');
    WHEN 'using' THEN EXECUTE replace(stmt, 'X', '$1') USING 7;
    WHEN 'do' THEN EXECUTE format('DO $d$ DECLARE vx int := 7; BEGIN %s; END $d$', body);
    WHEN 'plpgsql' THEN EXECUTE format('CREATE OR REPLACE FUNCTION a365calls.f(vx int) RETURNS void LANGUAGE plpgsql AS $d$ BEGIN %s; END $d$', body); PERFORM a365calls.f(7);
    WHEN 'sql' THEN EXECUTE format('CREATE OR REPLACE FUNCTION a365calls.g(vx int) RETURNS void LANGUAGE sql AS $d$ %s $d$', body); PERFORM a365calls.g(7);
    WHEN 'procedure' THEN EXECUTE format('CREATE OR REPLACE PROCEDURE a365calls.pr(vx int) LANGUAGE plpgsql AS $d$ BEGIN %s; END $d$', body); CALL a365calls.pr(7);
    WHEN 'trigger' THEN EXECUTE format('CREATE OR REPLACE FUNCTION a365calls.t() RETURNS trigger LANGUAGE plpgsql AS $d$ DECLARE vx int := 7; BEGIN %s; RETURN NULL; END $d$', body); CREATE TEMP TABLE tt (a int); CREATE TRIGGER z AFTER INSERT ON tt FOR EACH ROW EXECUTE FUNCTION a365calls.t(); INSERT INTO tt VALUES (1); DROP TABLE tt;
    WHEN 'loop' THEN EXECUTE format('DO $d$ DECLARE vx int := 7; BEGIN FOR i IN 1..8 LOOP %s; END LOOP; END $d$', body);
    WHEN 'cursor' THEN EXECUTE format('DO $d$ DECLARE vx int := 7; r record; BEGIN FOR r IN %s LOOP INSERT INTO a365calls.dst VALUES (9, r.b); END LOOP; END $d$', regexp_replace(body, '^INSERT INTO dst (\(b\) )?', ''));
  END CASE;
  RETURN a365calls.got();
END $f$;
INSERT INTO places VALUES
(1, 'values', 'INSERT INTO dst VALUES (1, @), (2, @), (3, @)'), (2, 'select list', 'INSERT INTO dst SELECT a, @ AS b FROM src'), (3, 'update', 'UPDATE dst SET b = @ FROM src WHERE src.a = dst.a'),
(4, 'merge insert', 'MERGE INTO dst USING src ON false WHEN NOT MATCHED THEN INSERT VALUES (src.a, @)'), (5, 'merge update', 'MERGE INTO dst USING src ON src.a = dst.a WHEN MATCHED THEN UPDATE SET b = @'),
(6, 'returning', 'WITH r AS (UPDATE dst SET b = 0 RETURNING @ AS b) INSERT INTO dst (b) SELECT b FROM r'), (7, 'on conflict', 'INSERT INTO dst SELECT a, @ FROM src ON CONFLICT DO NOTHING'),
(8, 'limit', 'INSERT INTO dst (b) SELECT @ AS b FROM src LIMIT 2'), (9, 'order by', 'INSERT INTO dst (b) SELECT @ AS b FROM src ORDER BY 1 DESC'), (10, 'case', 'INSERT INTO dst (b) SELECT CASE WHEN a > 2 THEN @ ELSE 0 END AS b FROM src'),
(11, 'aggregate', 'INSERT INTO dst (b) SELECT sum(@)::int AS b FROM src'), (12, 'filter', 'INSERT INTO dst (b) SELECT count(*) FILTER (WHERE @ > 0)::int AS b FROM src'), (13, 'window', 'INSERT INTO dst (b) SELECT sum(@) OVER (ORDER BY a)::int AS b FROM src'),
(14, 'where', 'INSERT INTO dst (b) SELECT a AS b FROM src WHERE @ > 0'), (15, 'where, after another', 'INSERT INTO dst (b) SELECT a AS b FROM src WHERE a > 2 AND @ > 0'), (16, 'having', 'INSERT INTO dst (b) SELECT a AS b FROM src GROUP BY a HAVING @ > 0'),
(17, 'join', 'INSERT INTO dst (b) SELECT x.a AS b FROM src x JOIN src y ON x.a = y.a AND @ > 0'), (18, 'left join', 'INSERT INTO dst (b) SELECT x.a AS b FROM src x LEFT JOIN src y ON x.a = y.a AND @ > 0'),
(19, 'FROM query', 'INSERT INTO dst (b) SELECT q.b FROM (SELECT @ AS b FROM src) q'), (20, 'WITH', 'INSERT INTO dst (b) WITH q AS MATERIALIZED (SELECT @ AS b FROM src) SELECT q.b FROM q, src'), (21, 'lateral', 'INSERT INTO dst (b) SELECT z.b FROM src x, LATERAL (SELECT @ + 0 * x.a AS b OFFSET 0) z'),
(22, 'union all', 'INSERT INTO dst (b) SELECT @ AS b FROM src UNION ALL SELECT @ FROM src'), (23, 'function in FROM', 'INSERT INTO dst (b) SELECT f AS b FROM src, @ f'), (24, 'argument', 'INSERT INTO dst (b) SELECT abs(@) AS b FROM src'),
-- (An InitPlan runs once, or once for each row of the query around that it reads: not for each row of its own.)
(30, 'initplan', 'INSERT INTO dst (b) SELECT (SELECT @) AS b FROM src'), (31, 'initplan in where', 'INSERT INTO dst (b) SELECT a AS b FROM src WHERE a > 0 * (SELECT @)'), (32, 'correlated', 'INSERT INTO dst (b) SELECT (SELECT @ + 0 * y.a) AS b FROM src y'),
(33, 'initplan of a correlated one', 'INSERT INTO dst (b) SELECT (SELECT max(x.a) FROM src x WHERE x.a <= (SELECT @ + 100 * y.a)) AS b FROM src y'), (34, 'another', 'INSERT INTO dst (b) SELECT (SELECT sum(x.a)::int FROM src x WHERE x.a <= (SELECT max(z.a) + 0 * @ FROM src z WHERE z.a <= y.a)) AS b FROM src y'),
(35, 'condition of a correlated one', 'INSERT INTO dst (b) SELECT (SELECT max(x.a) FROM src x WHERE x.a <= y.a AND @ > 0) AS b FROM src y');
SELECT how, place, string_agg(f || ' ' || tried(how, replace(stmt, '@', f)), ', ' ORDER BY o) FROM places, unnest('{do,plpgsql,sql,trigger,using}'::text[]) WITH ORDINALITY h (how, ho), unnest('{pv(),pv(7),pv(X),qv(X),dv(7)}'::text[]) WITH ORDINALITY u (f, o) GROUP BY ho, how, id, place ORDER BY id, ho;
-- STABLE ones: for each row too, but once in a condition that no row changes.
SELECT how, place, string_agg(f || ' ' || tried(how, replace(stmt, '@', f)), ', ' ORDER BY o) FROM places, unnest('{do,sql,execute}'::text[]) WITH ORDINALITY h (how, ho), unnest('{ps(),ps(7),ds(X)}'::text[]) WITH ORDINALITY u (f, o) WHERE id IN (1, 2, 3, 4, 10, 11, 14, 15, 16, 19, 24, 30, 32, 33, 34, 35) GROUP BY ho, how, id, place ORDER BY id, ho;
-- IMMUTABLE ones over constants, folded as the statement is planned.
SELECT how, place, string_agg(f || ' ' || tried(how, replace(stmt, '@', f)), ', ' ORDER BY o) FROM places, unnest('{do,execute}'::text[]) WITH ORDINALITY h (how, ho), unnest('{pi(7),pi(X)}'::text[]) WITH ORDINALITY u (f, o) WHERE id IN (1, 2, 3, 4, 11, 14, 30, 33) GROUP BY ho, how, id, place ORDER BY id, ho;
-- A statement run again and again (its plan is a generic one after five), and a cursor's rows.
SELECT how, place, string_agg(f || ' ' || tried(how, replace(stmt, '@', f)), ', ' ORDER BY o) FROM places, unnest('{loop,cursor}'::text[]) WITH ORDINALITY h (how, ho), unnest('{pv(),pv(X),dv(7)}'::text[]) WITH ORDINALITY u (f, o) WHERE id IN (2, 10, 11, 15, 19, 21, 30, 33) OR how = 'loop' AND id IN (1, 3, 4, 5) GROUP BY ho, how, id, place ORDER BY id, ho;
-- What a table calls: defaults, a CHECK, a trigger's condition, a generated column.
SELECT how, t, tried(how, format('INSERT INTO %s (a) VALUES (1), (2), (3); INSERT INTO dst (b) SELECT b FROM %1$s; DELETE FROM %1$s', t)) AS rows, tried(how, format('INSERT INTO %s (a) SELECT a FROM src; INSERT INTO dst (b) SELECT b FROM %1$s; DELETE FROM %1$s', t)) AS query, tried(how, format('INSERT INTO %s (a) VALUES (1), (2), (3); UPDATE %1$s SET a = a + 1%s; INSERT INTO dst (b) SELECT b FROM %1$s; DELETE FROM %1$s', t, CASE WHEN t LIKE 'def%' THEN ', b = DEFAULT' END)) AS updated, tried(how, format('MERGE INTO %s t USING src ON false WHEN NOT MATCHED THEN INSERT (a) VALUES (src.a); INSERT INTO dst (b) SELECT b FROM %1$s; DELETE FROM %1$s', t)) AS merged FROM unnest('{def,def7,defq,defd,chk,trg,gen}'::text[]) WITH ORDINALITY x (t, o), unnest('{do,sql,procedure,execute}'::text[]) WITH ORDINALITY h (how, ho) ORDER BY o, ho;
-- At the top level, prepared, and by a cursor there.
SELECT reset(); INSERT INTO def (a) VALUES (1), (2), (3); SELECT count(DISTINCT b), nextval('n') FROM def; DELETE FROM def; PREPARE p (int) AS INSERT INTO def7 (a) SELECT a FROM src WHERE a <= $1; EXECUTE p(3); EXECUTE p(4); SELECT count(*), count(DISTINCT b) FROM def7; DELETE FROM def7; BEGIN; DECLARE c CURSOR FOR SELECT a, pv(7) > 0 AS ran, dv() - lag(a, 0) OVER () > 0 AS other FROM src; FETCH 2 FROM c; FETCH 2 FROM c; COMMIT; SELECT nextval('n');
-- A policy is asked of each row, whatever it reads: its USING of those there, its WITH CHECK of those written. (Asked of the first alone, it let the others past.)
CREATE ROLE a365calls_u; GRANT ALL ON SCHEMA a365calls TO a365calls_u; GRANT ALL ON ALL TABLES IN SCHEMA a365calls TO a365calls_u; GRANT ALL ON SEQUENCE n TO a365calls_u; CREATE TABLE pol (a int, b int); GRANT ALL ON pol TO a365calls_u; INSERT INTO pol VALUES (1, 0), (2, 0), (3, 0), (4, 0); ALTER TABLE pol ENABLE ROW LEVEL SECURITY;
CREATE FUNCTION asked(stmt text) RETURNS text LANGUAGE plpgsql AS 'DECLARE r text; BEGIN PERFORM setval(''a365calls.n'', 1, false); SET LOCAL ROLE a365calls_u; EXECUTE stmt; EXECUTE format(''DO $d$ BEGIN %s; END $d$'', regexp_replace(stmt, ''^SELECT'', ''PERFORM'')); RESET ROLE; RETURN nextval(''a365calls.n'') - 1; END';
CREATE POLICY p ON pol USING (ps(7) > 0); SELECT asked('SELECT * FROM pol'), asked('UPDATE pol SET b = 1'), asked('INSERT INTO pol VALUES (9, 9), (10, 10)'), asked('DELETE FROM pol WHERE a > 8');
ALTER POLICY p ON pol USING (pv(7) > 0); SELECT asked('SELECT * FROM pol'), asked('INSERT INTO pol VALUES (9, 9), (10, 10)'), asked('DELETE FROM pol WHERE a > 8');
ALTER POLICY p ON pol USING (true) WITH CHECK (ps(7) > 0); SELECT asked('SELECT * FROM pol'), asked('UPDATE pol SET b = 1'), asked('INSERT INTO pol VALUES (9, 9), (10, 10)'), asked('DELETE FROM pol WHERE a > 8');
ALTER POLICY p ON pol USING (ps(7) > 0) WITH CHECK (true); CREATE POLICY q ON pol USING (a > 2); SELECT asked('SELECT * FROM pol'), asked('SELECT * FROM pol WHERE ps(7) > 0'); CREATE POLICY r ON pol AS RESTRICTIVE USING (ps() > 0); SELECT asked('SELECT * FROM pol'), asked('UPDATE pol SET b = 1');
CREATE VIEW polv AS SELECT * FROM dst WHERE ps(7) > 0 WITH CHECK OPTION; SELECT reset(); INSERT INTO polv VALUES (1, 1), (2, 2), (3, 3); SELECT nextval('n') - 1; SELECT reset(); DO $$ BEGIN INSERT INTO polv SELECT generate_series(1, 3), 5; END $$; SELECT nextval('n') - 1;
DROP POLICY q ON pol; DROP POLICY r ON pol; CREATE FUNCTION twice() RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN nextval(''a365calls.n'') <= 2; END'; ALTER POLICY p ON pol USING (true) WITH CHECK (twice()); GRANT SELECT ON pol TO a365calls_u; SET ROLE a365calls_u;
SELECT setval('n', 1, false); DO $$ BEGIN INSERT INTO pol SELECT generate_series(1, 5); END $$; SELECT nextval('n') - 1; SELECT setval('n', 1, false); INSERT INTO pol SELECT generate_series(1, 5); SELECT nextval('n') - 1; SELECT setval('n', 1, false); DO $$ BEGIN UPDATE pol SET b = 7; END $$; SELECT setval('n', 1, false); DO $$ BEGIN INSERT INTO pol VALUES (6, 6), (7, 7); END $$; RESET ROLE; SELECT count(*), count(*) FILTER (WHERE b = 7) FROM pol;
DROP TABLE pol; DROP OWNED BY a365calls_u; DROP ROLE a365calls_u;
-- So where a function of the check reads what changes from row to row: a setting that a trigger, or the statement itself, sets for each.
CREATE ROLE a365calls_s; GRANT ALL ON SCHEMA a365calls TO a365calls_s; CREATE FUNCTION open_now() RETURNS boolean LANGUAGE plpgsql STABLE AS 'BEGIN RETURN current_setting(''a365.ok'', true) = ''y''; END'; CREATE FUNCTION open_for(int) RETURNS boolean LANGUAGE sql STABLE AS 'SELECT current_setting(''a365.ok'', true) = ''y'' AND $1 = 7';
CREATE FUNCTION sets() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''a365.ok'', CASE WHEN NEW.a = 1 THEN ''y'' ELSE ''n'' END, false); RETURN NEW; END'; CREATE FUNCTION turn(int) RETURNS text LANGUAGE sql AS 'SELECT set_config(''a365.ok'', CASE WHEN $1 = 1 THEN ''y'' ELSE ''n'' END, false)';
CREATE TABLE st (a int, b text); CREATE TABLE sq (a int, b text); CREATE TRIGGER z BEFORE INSERT OR UPDATE ON st FOR EACH ROW EXECUTE FUNCTION sets(); ALTER TABLE st ENABLE ROW LEVEL SECURITY; ALTER TABLE sq ENABLE ROW LEVEL SECURITY;
CREATE TABLE vt (a int, b text); CREATE VIEW vs AS SELECT * FROM vt WHERE open_now() WITH CHECK OPTION; CREATE VIEW vs7 AS SELECT * FROM vt WHERE open_for(7) WITH CHECK OPTION; CREATE TRIGGER z BEFORE INSERT ON vt FOR EACH ROW EXECUTE FUNCTION sets(); GRANT ALL ON st, sq, vt, vs, vs7 TO a365calls_s;
-- (By itself and in a DO block: refused or stored, then the rows of the three tables.)
CREATE FUNCTION refused(stmt text) RETURNS text LANGUAGE plpgsql AS $f$
DECLARE r text := ''; f text;
BEGIN
  FOREACH f IN ARRAY ARRAY[stmt, format('DO $d$ BEGIN %s; END $d$', stmt)] LOOP
    PERFORM set_config('a365.ok', 'y', false);
    BEGIN SET LOCAL ROLE a365calls_s; EXECUTE f; RESET ROLE; r := r || 'stored '; EXCEPTION WHEN insufficient_privilege OR with_check_option_violation THEN r := r || 'refused '; END;
  END LOOP;
  RETURN r || (SELECT count(*) FROM st) || ' ' || (SELECT count(*) FROM sq) || ' ' || (SELECT count(*) FROM vt);
END $f$;
CREATE POLICY p ON st USING (true) WITH CHECK (open_now()); CREATE POLICY p ON sq USING (true) WITH CHECK (open_now());
SELECT refused('INSERT INTO st SELECT generate_series(1, 5)'), refused('INSERT INTO st VALUES (1), (2)'), refused('INSERT INTO sq SELECT g, turn(g) FROM generate_series(1, 5) g'), refused('INSERT INTO vs SELECT generate_series(1, 5)'), refused('INSERT INTO vs7 SELECT generate_series(1, 5)'), refused('INSERT INTO st VALUES (1)');
ALTER POLICY p ON st WITH CHECK (open_for(7)); ALTER POLICY p ON sq WITH CHECK (open_for(7));
SELECT refused('INSERT INTO st SELECT generate_series(1, 5)'), refused('INSERT INTO sq SELECT g, turn(g) FROM generate_series(1, 5) g'), refused('MERGE INTO st USING generate_series(1, 5) g ON false WHEN NOT MATCHED THEN INSERT (a) VALUES (g)');
DELETE FROM st; INSERT INTO st VALUES (1), (2), (3); INSERT INTO sq VALUES (1), (2), (3); ALTER POLICY p ON st USING (open_for(7)) WITH CHECK (true); ALTER POLICY p ON sq USING (open_now()) WITH CHECK (true);
SELECT refused('UPDATE st SET b = 1'), refused('UPDATE sq SET b = turn(a)'); SELECT * FROM st ORDER BY 1; SELECT * FROM sq ORDER BY 1;
DROP POLICY p ON st; DROP POLICY p ON sq; CREATE POLICY p ON st USING (open_for(7)); CREATE POLICY p ON sq USING (open_now()); UPDATE st SET b = NULL; UPDATE sq SET b = NULL;
SELECT refused('UPDATE st SET b = 2'), refused('UPDATE sq SET b = turn(a)'), refused('INSERT INTO st SELECT generate_series(1, 5)'); SELECT * FROM st ORDER BY 1; SELECT * FROM sq ORDER BY 1;
DROP TABLE st, sq, vt CASCADE; DROP OWNED BY a365calls_s; DROP ROLE a365calls_s;
-- Tokens and ids made in a function are each row's own.
CREATE FUNCTION token() RETURNS text LANGUAGE sql AS 'SELECT md5(random()::text)'; CREATE TABLE keys (id int, t text DEFAULT token()); CREATE FUNCTION make(int) RETURNS void LANGUAGE sql AS 'INSERT INTO a365calls.keys (id) SELECT generate_series(1, $1)'; SELECT make(20); DO $$ BEGIN INSERT INTO keys SELECT a, token() FROM src; UPDATE keys SET t = token() WHERE id < 5; END $$; SELECT count(*), count(DISTINCT t) FROM keys;
SET client_min_messages = error; DROP SCHEMA a365calls CASCADE;
