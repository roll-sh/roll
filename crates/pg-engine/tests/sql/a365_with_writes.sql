-- A statement in the WITH of one that is rewritten through views is a statement of its own: the rights, policies, check options and barriers it is under are those of the relation it names, for the role that runs it, whatever view the statement around it writes. (Each group again once the policy lets the rows through: then the same statements reach them.)
CREATE ROLE a365ww_own; CREATE ROLE a365ww_usr; CREATE SCHEMA a365ww; GRANT CREATE, USAGE ON SCHEMA a365ww TO a365ww_own, a365ww_usr; SET search_path = a365ww; SET client_min_messages = notice;
SET ROLE a365ww_own; CREATE TABLE base (id int, w text, n int); INSERT INTO base VALUES (1, 'bo', 0), (2, 'bm', 5), (3, 'BM', 5); CREATE TABLE lg (t text); CREATE TABLE sec (id int, n int); INSERT INTO sec VALUES (1, 1);
CREATE TABLE own (id int, w text, n int); INSERT INTO own TABLE base; ALTER TABLE own ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON own USING (w = current_setting('a365.w')) WITH CHECK (w = current_setting('a365.w')); GRANT ALL ON own TO a365ww_usr;
CREATE VIEW ruled AS SELECT * FROM base; CREATE RULE u AS ON UPDATE TO ruled DO INSTEAD INSERT INTO lg VALUES ('upd ' || old.id); CREATE RULE d AS ON DELETE TO ruled DO INSTEAD INSERT INTO lg VALUES ('del ' || old.id); CREATE VIEW plain AS SELECT * FROM ruled; CREATE VIEW barred WITH (security_barrier) AS SELECT * FROM ruled WHERE lower(w) = 'bm'; CREATE VIEW twice WITH (security_barrier) AS SELECT * FROM barred WHERE n = 5; CREATE VIEW checked AS SELECT * FROM ruled WHERE n = 5 WITH CASCADED CHECK OPTION; CREATE VIEW ownv AS SELECT * FROM own WHERE n = 5 WITH CHECK OPTION; GRANT ALL ON ruled, plain, barred, twice, checked TO a365ww_usr;
CREATE FUNCTION state(logged bool) RETURNS text LANGUAGE sql SECURITY DEFINER SET search_path = a365ww AS $$ SELECT 'left: ' || coalesce((SELECT string_agg(id || w || n, ' ' ORDER BY id, n) FROM own), 'none') || CASE WHEN logged THEN '; log: ' || coalesce((SELECT string_agg(t, ', ' ORDER BY t) FROM lg), 'none') ELSE '' END $$;
RESET ROLE; SET ROLE a365ww_usr; CREATE FUNCTION try(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE s text; n int; BEGIN BEGIN EXECUTE q; GET DIAGNOSTICS n = ROW_COUNT; s := n || ' rows; ' || state(q !~ 'barred|twice'); RAISE EXCEPTION USING errcode = 'P9999', message = s; EXCEPTION WHEN sqlstate 'P9999' THEN RETURN sqlerrm; WHEN others THEN RETURN sqlstate || ' ' || sqlerrm; END; END $$;
CREATE TABLE asks (n serial, q text); INSERT INTO asks (q) SELECT format(s, v) FROM unnest(ARRAY['ruled', 'plain', 'barred', 'twice', 'checked']) WITH ORDINALITY a(v, i), unnest(ARRAY[
  'WITH q AS (DELETE FROM own RETURNING id) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id',
  'WITH q AS (DELETE FROM own) DELETE FROM %s',
  'WITH q AS (UPDATE own SET n = 7 RETURNING id) DELETE FROM %s v USING q WHERE q.id = v.id',
  'WITH q AS (UPDATE own SET n = n + 1 WHERE id = 1 RETURNING *) UPDATE %s v SET n = 5 WHERE EXISTS (SELECT FROM q)',
  'WITH q AS (INSERT INTO own VALUES (9, ''zz'', 1) RETURNING id) UPDATE %s SET n = 5 FROM q',
  'WITH q AS (INSERT INTO own SELECT id + 10, w, n FROM base_ids()) UPDATE %s SET n = 5',
  'WITH q AS (MERGE INTO own USING generate_series(1, 4) g ON g = id WHEN MATCHED AND g < 3 THEN DELETE WHEN MATCHED THEN UPDATE SET n = 0 WHEN NOT MATCHED THEN DO NOTHING RETURNING id) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id',
  'WITH q AS (SELECT id FROM own) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id',
  'WITH p AS (DELETE FROM own WHERE id = 1 RETURNING id), q AS (UPDATE own SET n = 8 WHERE id = 2 RETURNING id) DELETE FROM %s v USING p, q WHERE v.id IN (p.id, q.id)',
  'WITH q AS (DELETE FROM sec RETURNING id) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id',
  'WITH q AS (SELECT id FROM sec) DELETE FROM %s v USING q WHERE q.id = v.id']) WITH ORDINALITY b(s, j) ORDER BY i, j;
RESET ROLE; SET ROLE a365ww_own; CREATE FUNCTION base_ids() RETURNS TABLE (id int, w text, n int) LANGUAGE sql SECURITY DEFINER SET search_path = a365ww AS 'SELECT * FROM base'; RESET ROLE; SET ROLE a365ww_usr;
SET a365.w = 'none'; SELECT q FROM asks WHERE n < 12 ORDER BY n; SELECT n, try(q) FROM asks ORDER BY n;
SET a365.w = 'bm'; SELECT n, try(q) FROM asks ORDER BY n;
-- The policy gone: what it hid.
RESET ROLE; SET ROLE a365ww_own; ALTER POLICY p ON own USING (true) WITH CHECK (true); RESET ROLE; SET ROLE a365ww_usr; SELECT n, try(q) FROM asks ORDER BY n;
-- Through a view on that table, too: the check option is that view's, and the rights are its owner's.
RESET ROLE; SET ROLE a365ww_own; GRANT ALL ON ownv TO a365ww_usr; RESET ROLE; SET ROLE a365ww_usr;
SELECT v, try(format('WITH q AS (UPDATE ownv SET n = 6 WHERE id = 2 RETURNING id) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id', v)), try(format('WITH q AS (DELETE FROM ownv RETURNING id) UPDATE %s v SET n = 5 FROM q WHERE q.id = v.id', v)), try(format('WITH q AS (INSERT INTO ownv VALUES (8, ''x'', 5) RETURNING id) DELETE FROM %s', v)) FROM unnest(ARRAY['ruled', 'plain', 'barred', 'twice', 'checked']) v;
-- Prepared, in a function and as a cursor's loop.
RESET ROLE; SET ROLE a365ww_own; ALTER POLICY p ON own USING (w = 'bm') WITH CHECK (w = 'bm'); RESET ROLE; SET ROLE a365ww_usr; SET plan_cache_mode = force_generic_plan;
PREPARE s(int) AS WITH q AS (DELETE FROM own WHERE id >= $1 RETURNING id) UPDATE barred v SET n = 5 FROM q WHERE q.id = v.id; BEGIN; EXECUTE s(1); SELECT state(false); ROLLBACK; BEGIN; EXECUTE s(3); SELECT state(false); ROLLBACK;
CREATE FUNCTION f(a int) RETURNS bigint LANGUAGE sql AS 'WITH q AS (DELETE FROM own WHERE id >= a RETURNING id) UPDATE barred v SET n = 5 FROM q WHERE q.id = v.id; SELECT count(*) FROM own'; BEGIN; SELECT f(1); SELECT state(false); ROLLBACK;
CREATE FUNCTION g(a int) RETURNS text LANGUAGE plpgsql AS $$ BEGIN WITH q AS (UPDATE own SET n = 9 WHERE id >= a RETURNING id) DELETE FROM twice v USING q WHERE q.id = v.id; RETURN state(false); END $$; BEGIN; SELECT g(1); ROLLBACK;
RESET ROLE; SET client_min_messages = error; DROP SCHEMA a365ww CASCADE; DROP ROLE a365ww_own; DROP ROLE a365ww_usr;
