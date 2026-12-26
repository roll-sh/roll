-- The rules of a relation any number of views down, for every write: 25 statements at three levels, what they answer and leave.
CREATE SCHEMA a365u; SET search_path = a365u;
CREATE TABLE b (id int PRIMARY KEY, a int DEFAULT 5, v text); CREATE TABLE lg (t text);
CREATE VIEW v1 AS SELECT * FROM b; CREATE VIEW v2 AS SELECT v AS x, id AS i, a FROM v1 WHERE id < 90; CREATE VIEW v3 AS SELECT i AS k, x, a FROM v2 WHERE i > 0; CREATE VIEW v4 AS SELECT z.k AS k, z.a, z.x FROM v3 z;
CREATE FUNCTION fill() RETURNS void LANGUAGE sql AS $$ TRUNCATE b, lg; INSERT INTO b SELECT i, i, 'x' || i FROM generate_series(1, 6) i; $$;
CREATE FUNCTION state() RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT coalesce((SELECT string_agg(id || ':' || coalesce(a::text, '-') || ':' || coalesce(v, '-'), ' ' ORDER BY id) FROM b), '') || ' | ' || coalesce((SELECT string_agg(t, ' ' ORDER BY t) FROM lg), '') $$;
CREATE FUNCTION go() RETURNS SETOF text LANGUAGE plpgsql AS $$ DECLARE q text; w text; r text; BEGIN
 FOREACH w IN ARRAY ARRAY['v2', 'v3', 'v4'] LOOP FOREACH q IN ARRAY ARRAY[
  'INSERT INTO % VALUES (''n'', 7, 70)', 'INSERT INTO % (!) VALUES (8), (9)', 'INSERT INTO % DEFAULT VALUES', 'INSERT INTO % (!) SELECT 10', 'INSERT INTO % (!) VALUES (11) RETURNING *', 'INSERT INTO % (!) VALUES (1) ON CONFLICT DO NOTHING', 'INSERT INTO % (!) VALUES (1) ON CONFLICT (!) DO UPDATE SET a = 99', 'INSERT INTO % (!, a) VALUES (12, DEFAULT)',
  'UPDATE % SET a = 50 WHERE ! = 1', 'UPDATE % SET a = a + 1', 'UPDATE % SET x = ''u'' WHERE ! IN (1, 2) RETURNING !, x', 'UPDATE % q SET a = 7 WHERE q.! = 3 RETURNING q.*', 'UPDATE % SET a = 5 FROM (VALUES (1), (2)) f (j) WHERE f.j = !', 'UPDATE % SET a = DEFAULT WHERE ! = 1', 'UPDATE % SET ! = ! + 100 WHERE ! = 4',
  'DELETE FROM % WHERE ! = 1', 'DELETE FROM %', 'DELETE FROM % WHERE ! = 2 RETURNING *', 'DELETE FROM % q USING (VALUES (1), (2)) f (j) WHERE f.j = q.! RETURNING q.!', 'DELETE FROM % WHERE EXISTS (SELECT FROM lg) OR ! = 5', 'DELETE FROM % WHERE ! = 3 AND a > (SELECT min(m.a) FROM b m)',
  'WITH c AS (DELETE FROM % WHERE ! = 1 RETURNING !) SELECT * FROM c', 'WITH c AS (INSERT INTO % (!) VALUES (15)) SELECT 1',
  'MERGE INTO % q USING (VALUES (1), (20)) f (j) ON f.j = q.! WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT (!) VALUES (j)', 'MERGE INTO % q USING (VALUES (1), (20)) f (j) ON f.j = q.! WHEN MATCHED THEN UPDATE SET a = 3'] LOOP
  PERFORM fill(); q := replace(replace(q, '%', w), '!', CASE w WHEN 'v2' THEN 'i' ELSE 'k' END); IF w <> 'v2' THEN q := replace(q, '(''n'', 7, 70)', CASE w WHEN 'v3' THEN '(7, ''n'', 70)' ELSE '(7, 70, ''n'')' END); END IF;
  r := ''; BEGIN IF q ~ 'RETURNING|SELECT 1$' THEN DECLARE x record; BEGIN FOR x IN EXECUTE q LOOP r := r || ' ' || x::text; END LOOP; END; ELSE EXECUTE q; END IF; EXCEPTION WHEN OTHERS THEN r := sqlstate || ' ' || sqlerrm; END;
  RETURN NEXT rpad(q, 60) || ' => ' || r || ' ## ' || state(); END LOOP; END LOOP; END $$;
-- instead, one action
CREATE RULE ri AS ON INSERT TO v1 DO INSTEAD INSERT INTO lg VALUES ('i' || new.id || coalesce(new.v, '-') || coalesce(new.a::text, '-')); CREATE RULE ru AS ON UPDATE TO v1 DO INSTEAD INSERT INTO lg VALUES ('u' || old.id || new.id || coalesce(new.v, '-') || coalesce(new.a::text, '-')); CREATE RULE rd AS ON DELETE TO v1 DO INSTEAD INSERT INTO lg VALUES ('d' || old.id); SELECT go();
-- instead nothing
CREATE OR REPLACE RULE ri AS ON INSERT TO v1 DO INSTEAD NOTHING; CREATE OR REPLACE RULE ru AS ON UPDATE TO v1 DO INSTEAD NOTHING; CREATE OR REPLACE RULE rd AS ON DELETE TO v1 DO INSTEAD NOTHING; SELECT go();
-- also
CREATE OR REPLACE RULE ri AS ON INSERT TO v1 DO ALSO INSERT INTO lg VALUES ('i' || new.id); CREATE OR REPLACE RULE ru AS ON UPDATE TO v1 DO ALSO INSERT INTO lg VALUES ('u' || old.id); CREATE OR REPLACE RULE rd AS ON DELETE TO v1 DO ALSO INSERT INTO lg VALUES ('d' || old.id); SELECT go();
-- conditional instead
CREATE OR REPLACE RULE ri AS ON INSERT TO v1 WHERE new.id > 8 DO INSTEAD INSERT INTO lg VALUES ('i' || new.id); CREATE OR REPLACE RULE ru AS ON UPDATE TO v1 WHERE old.id = 1 DO INSTEAD INSERT INTO lg VALUES ('u' || old.id); CREATE OR REPLACE RULE rd AS ON DELETE TO v1 WHERE old.id = 1 DO INSTEAD INSERT INTO lg VALUES ('d' || old.id); SELECT go();
-- returning rules on the table
DROP RULE ri ON v1; DROP RULE ru ON v1; DROP RULE rd ON v1; CREATE RULE ri AS ON INSERT TO b WHERE new.a = -1 DO ALSO NOTHING; CREATE RULE ru AS ON UPDATE TO v1 DO INSTEAD UPDATE b SET a = new.a + 1000 WHERE id = old.id RETURNING b.*; CREATE RULE rd AS ON DELETE TO v1 DO INSTEAD DELETE FROM b WHERE id = old.id AND id <> 2 RETURNING *; SELECT go();
-- rules on the table itself
DROP RULE ri ON b; DROP RULE ru ON v1; DROP RULE rd ON v1; CREATE RULE ri AS ON INSERT TO b DO ALSO INSERT INTO lg VALUES ('i' || new.id); CREATE RULE ru AS ON UPDATE TO b DO ALSO INSERT INTO lg VALUES ('u' || old.id); CREATE RULE rd AS ON DELETE TO b DO INSTEAD INSERT INTO lg VALUES ('d' || old.id); SELECT go();
-- INSTEAD OF trigger in the middle
CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO lg VALUES ('T' || TG_OP); RETURN coalesce(new, old); END $$; CREATE TRIGGER t INSTEAD OF INSERT OR UPDATE OR DELETE ON v2 FOR EACH ROW EXECUTE FUNCTION tr(); SELECT go(); DROP TRIGGER t ON v2; CREATE TRIGGER t INSTEAD OF INSERT OR UPDATE OR DELETE ON v3 FOR EACH ROW EXECUTE FUNCTION tr(); SELECT go(); DROP TRIGGER t ON v3;
-- rules on two levels, a view default, a check option
CREATE RULE x AS ON DELETE TO v3 DO INSTEAD INSERT INTO lg VALUES ('x' || old.k); ALTER VIEW v2 ALTER a SET DEFAULT 22; SELECT go(); DROP RULE x ON v3; CREATE OR REPLACE VIEW v3 AS SELECT i AS k, x, a FROM v2 WHERE i > 0 WITH CHECK OPTION; SELECT go();
RESET ALL; DROP SCHEMA a365u CASCADE;
-- By the view's names: RETURNING, defaults, conflicts, computed values.
CREATE SCHEMA a365u; SET search_path = a365u;
CREATE TABLE lg (t text); CREATE TABLE b (id int PRIMARY KEY, a int DEFAULT 5, v int DEFAULT 6); INSERT INTO b VALUES (1, 1, 1), (2, 2, 2), (3, 3, 3), (4, 4, 4);
CREATE RULE rd AS ON DELETE TO b DO ALSO INSERT INTO lg VALUES ('d' || old.id); CREATE RULE ru AS ON UPDATE TO b DO ALSO INSERT INTO lg VALUES ('u' || old.id || coalesce(new.a::text, 'null') || new.v); CREATE RULE ri AS ON INSERT TO b DO ALSO INSERT INTO lg VALUES ('i' || new.id || coalesce(new.a::text, 'null') || coalesce(new.v::text, 'null'));
CREATE VIEW v AS SELECT v AS x, id AS i, a FROM b WHERE v < 9; ALTER VIEW v ALTER a SET DEFAULT 50;
DELETE FROM v WHERE i = 1 RETURNING *; DELETE FROM v AS q WHERE q.i = 2 RETURNING q.*, i, x + 1, old.*, new.i; TABLE lg; TRUNCATE lg;
UPDATE v SET x = x + 1 WHERE i = 3 RETURNING x, old.x, new.*; UPDATE v SET a = DEFAULT, x = DEFAULT WHERE i = 3 RETURNING *; UPDATE v SET a = DEFAULT WHERE i = 3; TABLE lg; TRUNCATE lg;
INSERT INTO v (i) VALUES (10), (11) RETURNING *; INSERT INTO v (i, a) VALUES (12, DEFAULT), (13, 1); INSERT INTO v VALUES (7, 14); INSERT INTO v DEFAULT VALUES; TABLE lg; TRUNCATE lg; TABLE b;
UPDATE v SET x = 1 FROM (VALUES (3), (4)) y (j) WHERE i = j RETURNING v.i, j; DELETE FROM v USING (VALUES (10)) y (j) WHERE i = j RETURNING v.*, j; DELETE FROM a365u.v WHERE a365u.v.i = 11; TABLE lg; TRUNCATE lg;
UPDATE v SET x = 2 WHERE EXISTS (SELECT FROM lg WHERE t = v.i::text) OR i IN (SELECT 12); TABLE lg; MERGE INTO v USING (VALUES (3)) y (j) ON i = j WHEN MATCHED THEN DELETE;
CREATE VIEW w AS SELECT * FROM v; UPDATE w SET x = 5 WHERE i = 12 RETURNING *; DELETE FROM w WHERE w.i = 13 RETURNING i; TABLE lg; MERGE INTO w USING (VALUES (3)) y (j) ON i = j WHEN MATCHED THEN DELETE;
CREATE VIEW mv AS WITH x AS (SELECT 1) SELECT * FROM x;
TABLE b;
RESET ALL; DROP SCHEMA a365u CASCADE;
-- As many columns as a query has: `*` into a view.
CREATE SCHEMA a365u; SET search_path = a365u;
CREATE TABLE b (id int, a int DEFAULT 5, v text); CREATE TABLE s (x text, y int, z int); INSERT INTO s VALUES ('p', 1, 10), ('q', 2, 20); CREATE VIEW v AS SELECT v AS x, id AS i, a FROM b; CREATE VIEW w AS SELECT * FROM v;
INSERT INTO v SELECT * FROM s; INSERT INTO w SELECT * FROM s; INSERT INTO v SELECT x, y FROM s; INSERT INTO v SELECT s.* FROM s UNION ALL SELECT 'u', 3, 30; INSERT INTO v TABLE s; INSERT INTO v SELECT s.*, 1 FROM s; INSERT INTO v SELECT 'k', '7'; TABLE b;
CREATE TABLE lg (t text); CREATE RULE r AS ON INSERT TO b DO ALSO INSERT INTO lg VALUES ('i' || new.id || coalesce(new.v, '-') || coalesce(new.a, 0)); TRUNCATE b;
INSERT INTO v SELECT * FROM s; INSERT INTO w SELECT * FROM s; INSERT INTO v SELECT x, y FROM s; INSERT INTO v SELECT s.* FROM s UNION ALL SELECT 'u', 3, 30; INSERT INTO v TABLE s; INSERT INTO v SELECT s.*, 1 FROM s; INSERT INTO v SELECT 'k', '7'; TABLE b; TABLE lg;
RESET ALL; DROP SCHEMA a365u CASCADE;
-- Two views above a view with DO INSTEAD.
CREATE SCHEMA a365u; SET search_path = a365u;
create table base35(a int, b text); create table log35(a int); create view v35a as select * from base35; create rule r as on insert to v35a do instead insert into log35 values (new.a); create rule d as on delete to v35a do instead nothing;
create view v35b as select * from v35a; create view v35c as select * from v35b; insert into base35 values (7,'keep'); insert into v35b values (1,'one'); insert into v35c values (2,'two'); delete from v35c where a = 7; select 'base' t, a from base35 union all select 'log', a from log35 order by 1, 2;
RESET ALL; DROP SCHEMA a365u CASCADE;
