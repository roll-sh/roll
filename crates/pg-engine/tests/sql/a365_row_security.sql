-- Which policies a statement is under (get_row_security_policies). Every policy has a bit of column f for USING and one
-- for WITH CHECK; a row lacking one bit shows what the statement does under that policy: the rows it changed or returned,
-- or e where it is refused. x: over the row there without each bit in turn; y: with a new row without it. The last
-- figure is of the row with all bits.
CREATE SCHEMA a365s;
SET search_path = a365s;
CREATE ROLE a365s_w; CREATE ROLE a365s_o;
GRANT ALL ON SCHEMA a365s TO a365s_w, a365s_o;
SET client_min_messages = warning;
CREATE TABLE s (i int); INSERT INTO s VALUES (1); GRANT ALL ON s TO a365s_w;
CREATE FUNCTION make(cfg text[], kind text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE i int := 0; c text; p text[]; bits int := 2 * cardinality(cfg); f int := (1 << (2 * cardinality(cfg))) - 1;
BEGIN
  DROP TABLE IF EXISTS t CASCADE;
  EXECUTE 'CREATE TABLE t (id int PRIMARY KEY, f int, v int DEFAULT 0)' || CASE kind WHEN 'part' THEN ' PARTITION BY LIST (id)' ELSE '' END;
  IF kind = 'part' THEN CREATE TABLE t1 PARTITION OF t FOR VALUES IN (0, 2, 4, 6, 8, 10); CREATE TABLE t2 PARTITION OF t DEFAULT; END IF;
  IF kind = 'inh' THEN CREATE TABLE t1 () INHERITS (t); INSERT INTO t1 SELECT k, f & ~(1 << k) FROM generate_series(0, bits, 2) k; END IF;
  INSERT INTO t SELECT k, f & ~(1 << k) FROM generate_series(0, bits) k ON CONFLICT DO NOTHING;
  IF kind = 'inh' THEN DELETE FROM ONLY t WHERE id % 2 = 0; END IF;
  FOREACH c IN ARRAY cfg LOOP
    p := string_to_array(c, ' ');
    EXECUTE format('CREATE POLICY p%s ON t AS %s FOR %s', i, p[1], p[2]) || CASE WHEN p[2] <> 'INSERT' THEN format(' USING ((f >> %s) & 1 = 1)', 2 * i) ELSE '' END
      || CASE WHEN p[2] IN ('SELECT', 'DELETE') OR p[3] = 'using' THEN '' ELSE format(' WITH CHECK ((f >> %s) & 1 = 1)', 2 * i + 1) END;
    i := i + 1;
  END LOOP;
  ALTER TABLE t ENABLE ROW LEVEL SECURITY;
  EXECUTE 'CREATE VIEW w ' || CASE kind WHEN 'invoker' THEN 'WITH (security_invoker) ' ELSE '' END || 'AS SELECT v, f, id FROM t';
  ALTER VIEW w OWNER TO a365s_o; GRANT ALL ON t, w TO a365s_w, a365s_o;
  RETURN bits;
END $$;
-- What `q` does as a365s_w: its rows, undone.
CREATE FUNCTION try(q text) RETURNS text LANGUAGE plpgsql SECURITY DEFINER AS $$
DECLARE n int;
BEGIN
  EXECUTE q;
  GET DIAGNOSTICS n = ROW_COUNT;
  RAISE EXCEPTION USING errcode = 'P0777', message = n;
EXCEPTION WHEN insufficient_privilege THEN RETURN 'e'; WHEN sqlstate 'P0777' THEN RETURN sqlerrm;
END $$;
ALTER FUNCTION try OWNER TO a365s_w;
CREATE TABLE q (n int GENERATED ALWAYS AS IDENTITY, q text);
INSERT INTO q (q) VALUES ('SELECT FROM %t WHERE id = %x'), ('SELECT FROM %t WHERE id = %x FOR UPDATE'), ('SELECT FROM %t WHERE id = %x FOR KEY SHARE'), ('SELECT FROM %t'),
 ('INSERT INTO %t (id, f) VALUES (99, %y)'), ('INSERT INTO %t (id, f) VALUES (99, %y) RETURNING 1'), ('INSERT INTO %t (id, f) VALUES (99, %y) RETURNING id'), ('INSERT INTO %t (id, f) SELECT 99, %y FROM %t o WHERE o.id = %e'),
 ('INSERT INTO %t (id, f) SELECT 99, %y FROM %t o WHERE o.id = %e RETURNING 1'),
 ('INSERT INTO %t (id, f) VALUES (99, %y) ON CONFLICT DO NOTHING'), ('INSERT INTO %t (id, f) VALUES (99, %y) ON CONFLICT (id) DO NOTHING'), ('INSERT INTO %t (id, f) VALUES (99, %y) ON CONFLICT (id) DO UPDATE SET v = 7'),
 ('INSERT INTO %t (id, f) VALUES (%x, %f) ON CONFLICT DO NOTHING'), ('INSERT INTO %t (id, f) VALUES (%e, %y) ON CONFLICT (id) DO NOTHING'), ('INSERT INTO %t (id, f) VALUES (%x, %f) ON CONFLICT (id) DO UPDATE SET v = 7'),
 ('INSERT INTO %t (id, f) VALUES (%e, %f) ON CONFLICT (id) DO UPDATE SET f = %y'), ('INSERT INTO %t (id, f) VALUES (%x, %f) ON CONFLICT (id) DO UPDATE SET v = 7 WHERE false'),
 ('UPDATE %t SET v = 1'), ('UPDATE %t SET v = v + 1'), ('UPDATE %t SET v = 1 RETURNING 1'), ('UPDATE %t SET v = 1 RETURNING old.v'), ('UPDATE %t SET v = 1 WHERE id = %x'), ('UPDATE %t SET f = %y WHERE id = %e'), ('UPDATE %t SET f = %y'),
 ('UPDATE %t SET v = 1 FROM %t o WHERE o.id = %e'), ('DELETE FROM %t'), ('DELETE FROM %t WHERE id = %x'), ('DELETE FROM %t RETURNING 1'), ('DELETE FROM %t RETURNING id'), ('DELETE FROM %t USING %t o WHERE o.id = %e'),
 ('MERGE INTO %t USING s ON %t.id = %x WHEN MATCHED THEN UPDATE SET v = 3'), ('MERGE INTO %t USING s ON %t.id = %e WHEN MATCHED THEN UPDATE SET f = %y'), ('MERGE INTO %t USING s ON %t.id = %x WHEN MATCHED THEN DELETE'),
 ('MERGE INTO %t USING s ON %t.id = %x WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT (id, f) VALUES (98, %f)'), ('MERGE INTO %t USING s ON %t.id = 77 WHEN NOT MATCHED THEN INSERT (id, f) VALUES (99, %y)'),
 ('MERGE INTO %t USING s ON %t.id = 77 WHEN NOT MATCHED THEN INSERT (id, f) VALUES (99, %y) RETURNING %t.id'), ('MERGE INTO %t USING s ON true WHEN MATCHED THEN UPDATE SET v = 1'), ('MERGE INTO %t USING s ON true WHEN MATCHED THEN DELETE'),
 ('UPDATE %t SET v = 1 WHERE %t IS NOT NULL'), ('UPDATE %t SET v = 1 RETURNING %t'), ('UPDATE %t SET v = 1 RETURNING *'), ('DELETE FROM %t WHERE %t.* IS NOT NULL'),
 ('MERGE INTO %t USING s ON true WHEN MATCHED AND s.i = 2 THEN DO NOTHING WHEN MATCHED THEN UPDATE SET v = 1'), ('MERGE INTO %t USING s ON true WHEN MATCHED AND s.i = 2 THEN DO NOTHING WHEN MATCHED THEN DELETE'),
 ('MERGE INTO %t USING s ON true WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING'), ('MERGE INTO %t USING s ON false WHEN NOT MATCHED BY SOURCE THEN DELETE WHEN NOT MATCHED THEN DO NOTHING'),
 ('MERGE INTO %t USING s ON true WHEN MATCHED AND %t IS NOT NULL THEN DELETE'), ('MERGE INTO %t USING s ON true WHEN MATCHED THEN UPDATE SET v = 1 RETURNING %t.id'), ('MERGE INTO %t USING s ON %t.id = 77 WHEN NOT MATCHED BY SOURCE AND %t.id = %x THEN DELETE');
CREATE FUNCTION run(cfg text[], kind text, name text) RETURNS TABLE (stmt text, x text, y text) LANGUAGE plpgsql AS $$
DECLARE bits int := make(cfg, kind); f int := (1 << (2 * cardinality(cfg))) - 1; r record; a text; k int;
BEGIN
  FOR r IN SELECT * FROM q ORDER BY n LOOP
    stmt := r.q; x := ''; y := ''; a := replace(replace(replace(r.q, '%t', name), '%e', bits::text), '%f', f::text);
    FOR k IN 0 .. bits LOOP
      IF a LIKE '%\%x%' THEN x := x || ' ' || try(replace(a, '%x', k::text)); END IF;
      IF a LIKE '%\%y%' THEN y := y || ' ' || try(replace(a, '%y', (f & ~(1 << k))::text)); END IF;
    END LOOP;
    IF a NOT LIKE '%\%x%' AND a NOT LIKE '%\%y%' THEN x := ' ' || try(a); END IF;
    RETURN NEXT;
  END LOOP;
END $$;
SELECT * FROM run('{PERMISSIVE ALL}', 'plain', 't');
SELECT * FROM run('{PERMISSIVE SELECT,PERMISSIVE INSERT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'plain', 't');
SELECT * FROM run('{PERMISSIVE ALL,RESTRICTIVE SELECT,RESTRICTIVE INSERT,RESTRICTIVE UPDATE,RESTRICTIVE DELETE}', 'plain', 't');
SELECT * FROM run('{PERMISSIVE INSERT,PERMISSIVE UPDATE using,PERMISSIVE DELETE}', 'plain', 't');
SELECT * FROM run('{PERMISSIVE ALL using,RESTRICTIVE ALL using}', 'plain', 't');
SELECT * FROM run('{PERMISSIVE SELECT,PERMISSIVE INSERT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'part', 't');
SELECT * FROM run('{PERMISSIVE SELECT,PERMISSIVE INSERT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'inh', 't');
SELECT * FROM run('{PERMISSIVE SELECT,PERMISSIVE INSERT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'plain', 'w');
SELECT * FROM run('{PERMISSIVE SELECT,PERMISSIVE INSERT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'invoker', 'w');
-- Through a view as its owner's policies have it, with security_invoker as the caller's.
CREATE FUNCTION as_view(kind text, role text) RETURNS TABLE (stmt text, x text) LANGUAGE plpgsql AS $$
DECLARE bits int := make('{PERMISSIVE ALL}', kind);
BEGIN
  EXECUTE format('ALTER POLICY p0 ON t TO %I', role);
  FOREACH stmt IN ARRAY ARRAY['SELECT FROM w', 'INSERT INTO w (id, f) VALUES (99, 3)', 'INSERT INTO w (id, f) VALUES (2, 3) ON CONFLICT (id) DO UPDATE SET v = 1', 'UPDATE w SET v = 1', 'DELETE FROM w', 'MERGE INTO w USING s ON w.id = 2 WHEN MATCHED THEN DELETE'] LOOP
    x := try(stmt); RETURN NEXT;
  END LOOP;
END $$;
SELECT 'owner, owner''s', * FROM as_view('plain', 'a365s_o'); SELECT 'owner, caller''s', * FROM as_view('plain', 'a365s_w');
SELECT 'invoker, owner''s', * FROM as_view('invoker', 'a365s_o'); SELECT 'invoker, caller''s', * FROM as_view('invoker', 'a365s_w');
ALTER VIEW w OWNER TO CURRENT_USER; SELECT try('UPDATE w SET v = 1');
-- Through two views: the inner one's owner's.
SELECT make('{PERMISSIVE ALL}', 'plain'); ALTER POLICY p0 ON t TO a365s_o; CREATE VIEW ww AS SELECT * FROM w; ALTER VIEW ww OWNER TO a365s_w;
SELECT try('UPDATE ww SET v = 1'), try('DELETE FROM ww'), try('INSERT INTO ww (id, f) VALUES (99, 3)'), try('MERGE INTO ww USING s ON true WHEN MATCHED THEN DELETE');
ALTER VIEW w SET (security_invoker); SELECT try('UPDATE ww SET v = 1'), try('DELETE FROM ww'), try('INSERT INTO ww (id, f) VALUES (99, 3)'), try('MERGE INTO ww USING s ON true WHEN MATCHED THEN DELETE');
-- A MERGE that doesn't read its target needs no privilege on what the SELECT policies read, and runs its source once.
CREATE TABLE hid (z int); INSERT INTO hid VALUES (1); CREATE SEQUENCE sq; GRANT ALL ON sq TO a365s_w;
SELECT make('{PERMISSIVE UPDATE,PERMISSIVE INSERT,PERMISSIVE DELETE}', 'plain'); CREATE POLICY s ON t FOR SELECT USING (id IN (SELECT z FROM hid)); DELETE FROM t WHERE f <> 63;
SELECT try('MERGE INTO t USING s ON true WHEN MATCHED THEN UPDATE SET v = 1'), try('MERGE INTO w USING s ON true WHEN MATCHED THEN DELETE'), try('MERGE INTO t USING s ON true WHEN MATCHED THEN UPDATE SET v = v + 1'),
 try('MERGE INTO t USING s ON true WHEN MATCHED AND s.i = 2 THEN DO NOTHING WHEN MATCHED THEN DELETE'), try('MERGE INTO t USING (SELECT nextval(''a365s.sq'')) x ON true WHEN MATCHED THEN UPDATE SET v = 1'),
 try('WITH c AS (INSERT INTO s VALUES (nextval(''a365s.sq'')) RETURNING i) MERGE INTO t USING c ON true WHEN MATCHED THEN UPDATE SET v = c.i');
SELECT last_value FROM sq;
-- WITH CHECK OPTION: for a row ON CONFLICT DO UPDATE changes in a partition, and those a MERGE changes in a partition and a child.
CREATE TABLE c (id int, a int NOT NULL, b int, UNIQUE (id, a)) PARTITION BY LIST (a);
CREATE TABLE c1 (junk int, b int, a int NOT NULL, id int); ALTER TABLE c1 DROP junk; ALTER TABLE c ATTACH PARTITION c1 DEFAULT; INSERT INTO c VALUES (1, 1, 1), (2, 2, 2);
CREATE VIEW cv AS SELECT b, a, id FROM c WHERE a <> 2 AND b < 6 WITH CHECK OPTION;
INSERT INTO cv (id, a, b) VALUES (1, 1, 5) ON CONFLICT (id, a) DO UPDATE SET b = 9;
INSERT INTO cv (id, a, b) VALUES (1, 1, 5) ON CONFLICT (id, a) DO UPDATE SET a = 2;
INSERT INTO cv (id, a, b) VALUES (2, 2, 5) ON CONFLICT (id, a) DO UPDATE SET b = 3;
INSERT INTO cv (id, a, b) VALUES (1, 1, 5) ON CONFLICT (id, a) DO UPDATE SET b = 4 RETURNING *;
MERGE INTO cv USING s ON cv.id = s.i WHEN MATCHED THEN UPDATE SET b = 9;
MERGE INTO cv USING s ON cv.id = s.i WHEN MATCHED THEN UPDATE SET b = 2 RETURNING cv.*;
CREATE TABLE i (id int, a int, b int); CREATE TABLE i1 (x int) INHERITS (i); INSERT INTO i VALUES (2, 1, 1); INSERT INTO i1 VALUES (1, 1, 5);
CREATE VIEW iv WITH (check_option = local) AS SELECT b, id FROM i WHERE b < 6;
MERGE INTO iv USING s ON iv.id = s.i WHEN MATCHED THEN UPDATE SET b = 6;
MERGE INTO iv USING s ON iv.id = s.i WHEN NOT MATCHED BY SOURCE THEN UPDATE SET b = 6;
MERGE INTO iv USING s ON iv.id = s.i WHEN MATCHED THEN UPDATE SET b = 4 RETURNING *;
SELECT * FROM c ORDER BY id; SELECT * FROM i ORDER BY id;
-- What a failing row's description shows: the columns the MERGE's actions assign.
CREATE TABLE d (id int, a int NOT NULL, b int CHECK (b < 9), secret text DEFAULT 'hid') PARTITION BY LIST (a); CREATE TABLE d1 (secret text DEFAULT 'hid', b int, a int NOT NULL, id int); ALTER TABLE d1 ADD CONSTRAINT d_b_check CHECK (b < 9);
ALTER TABLE d ATTACH PARTITION d1 DEFAULT; INSERT INTO d VALUES (1, 1, 1); GRANT SELECT (id), INSERT, UPDATE ON d TO a365s_w; SET ROLE a365s_w;
MERGE INTO d USING s ON d.id = s.i WHEN MATCHED THEN UPDATE SET a = NULL;
MERGE INTO d USING s ON d.id = s.i WHEN MATCHED THEN UPDATE SET b = 9;
MERGE INTO d USING s ON d.id = 7 WHEN NOT MATCHED THEN INSERT (id, a, b) VALUES (7, 7, 9);
MERGE INTO d USING s ON d.id = 7 WHEN NOT MATCHED THEN INSERT (id) VALUES (7);
RESET ROLE;
-- A view's own WHERE doesn't make the statement read its table.
SELECT make('{PERMISSIVE SELECT,PERMISSIVE UPDATE,PERMISSIVE DELETE}', 'plain');
CREATE VIEW v AS SELECT * FROM t WHERE v = 0 AND id <> 3; ALTER VIEW v OWNER TO a365s_o; GRANT ALL ON v TO a365s_w;
SELECT try('UPDATE v SET v = 1'), try('UPDATE v SET v = v + 1'), try('UPDATE v SET v = 1 WHERE id IN (0, 4, 5)'), try('DELETE FROM v'), try('DELETE FROM v RETURNING id');
-- The owner of the table, FORCE, BYPASSRLS, row_security = off.
SELECT make('{PERMISSIVE ALL}', 'plain'); ALTER TABLE t OWNER TO a365s_w;
SELECT try('UPDATE t SET v = 1'), try('INSERT INTO t VALUES (99, 0)'); ALTER TABLE t FORCE ROW LEVEL SECURITY; SELECT try('UPDATE t SET v = 1'), try('INSERT INTO t VALUES (99, 0)');
SET row_security = off; SELECT try('UPDATE t SET v = 1'), try('SELECT FROM t'), try('MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE'); ALTER ROLE a365s_w BYPASSRLS; SELECT try('UPDATE t SET v = 1'), try('INSERT INTO t VALUES (99, 0)'); RESET row_security; SELECT try('UPDATE t SET v = 1'); ALTER ROLE a365s_w NOBYPASSRLS;
-- A partition's BEFORE ROW trigger has the row before the policies: routed there, and moved there by an UPDATE or a MERGE.
CREATE FUNCTION up() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.b := NEW.b + 5; RETURN NEW; END $$;
CREATE TABLE p (id int, a int, b int, g int GENERATED ALWAYS AS (b * 2) STORED, PRIMARY KEY (id, a)) PARTITION BY LIST (a); CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2);
CREATE TABLE p1 (g int GENERATED ALWAYS AS (b * 2) STORED, junk int, b int, a int NOT NULL, id int NOT NULL); ALTER TABLE p1 DROP junk; ALTER TABLE p ATTACH PARTITION p1 FOR VALUES IN (1);
CREATE TRIGGER t BEFORE INSERT ON p1 FOR EACH ROW EXECUTE FUNCTION up();
CREATE POLICY s ON p FOR SELECT USING (true); CREATE POLICY i ON p FOR INSERT WITH CHECK (g < 20); CREATE POLICY u ON p FOR UPDATE USING (true) WITH CHECK (b < 20); INSERT INTO p VALUES (1, 2, 1);
ALTER TABLE p ENABLE ROW LEVEL SECURITY; GRANT ALL ON p TO a365s_w;
SELECT try('INSERT INTO p VALUES (3, 1, 4)'), try('INSERT INTO p VALUES (3, 1, 5)'), try('INSERT INTO p VALUES (3, 2, 9)'), try('INSERT INTO p VALUES (3, 2, 10)'), try('UPDATE p SET a = 1, b = 14'), try('UPDATE p SET a = 1, b = 15'), try('UPDATE p SET b = 19'), try('UPDATE p SET b = 20'),
 try('MERGE INTO p USING s ON true WHEN MATCHED THEN UPDATE SET a = 1, b = 14'), try('MERGE INTO p USING s ON true WHEN MATCHED THEN UPDATE SET a = 1, b = 15'), try('MERGE INTO p USING s ON false WHEN NOT MATCHED THEN INSERT VALUES (3, 1, 4)'), try('MERGE INTO p USING s ON false WHEN NOT MATCHED THEN INSERT VALUES (3, 1, 5)');
RESET client_min_messages;
SET search_path = public;
DROP SCHEMA a365s CASCADE;
DROP ROLE a365s_w, a365s_o;
