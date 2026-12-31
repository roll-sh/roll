-- System columns in texts that are bound for themselves: a PL/pgSQL expression, and what the display functions print, which a
-- dump is made of: as 18.6 has it, right after a rename, and taken back as it was given.
CREATE TABLE st_u(id int); CREATE TABLE st_u1() INHERITS (st_u); INSERT INTO st_u VALUES (1); INSERT INTO st_u1 VALUES (2); CREATE TABLE st_a(id int, v int); INSERT INTO st_a VALUES (1, 1), (2, 2);
CREATE FUNCTION st_body(body text, decl text DEFAULT 'x bigint') RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE r bigint; BEGIN
  EXECUTE format('CREATE OR REPLACE FUNCTION st_f() RETURNS bigint LANGUAGE plpgsql AS $f$DECLARE %s; i bigint; BEGIN %s RETURN x; END$f$', decl, body);
  EXECUTE 'SELECT st_f()' INTO r; RETURN r;
END $$;
SELECT q, st_body(format('x := %s;', q)) AS assign, st_body(format('SELECT %s INTO x;', q)) AS into_, st_body(format('IF %s = 1 THEN x := 1; ELSE x := 99; END IF;', q)) AS if_, st_body(format('CASE %s WHEN 1 THEN x := 1; ELSE x := 99; END CASE;', q)) AS case_,
  st_body(format('x := 5; WHILE x > %s LOOP x := x - 1; END LOOP;', q)) AS while_, st_body(format('x := 0; LOOP x := x + 1; EXIT WHEN x = %s OR x > 8; END LOOP;', q)) AS exit_, st_body(format('RETURN %s;', q)) AS return_, st_body('', format('x bigint := %s', q)) AS default_,
  st_body(format('x := 0; FOR i IN 1..%s LOOP x := x + 1; END LOOP;', q)) AS for_, st_body(format('EXECUTE ''SELECT $1'' INTO x USING %s;', q)) AS using_, st_body(format('EXECUTE $q$SELECT %s$q$ INTO x;', q)) AS execute_, st_body(format('ASSERT %s = 1; x := 1;', q)) AS assert_,
  st_body(format('DECLARE c CURSOR (k bigint) FOR SELECT k; BEGIN OPEN c(%s); FETCH c INTO x; CLOSE c; END;', q)) AS cursor_, st_body(format('x := (ARRAY[10, 20, 30])[%s];', q)) AS subscript_
FROM (VALUES ('(SELECT count(*) FROM st_u WHERE tableoid = ''st_u1''::regclass)'), ('(SELECT count(*) - 1 FROM st_u WHERE ctid = ''(0,1)'')')) x(q);
SELECT st_body('IF EXISTS (SELECT FROM st_u WHERE tableoid = ''st_u1''::regclass AND id = 2) AND NOT EXISTS (SELECT FROM st_u WHERE tableoid = ''st_u1''::regclass AND id = 1) THEN x := 1; ELSE x := 99; END IF;');
CREATE VIEW st_v1 AS SELECT id, ctid AS c, st_u.tableoid::regclass AS t, xmin FROM st_u;
CREATE VIEW st_v2 AS SELECT id FROM st_a WHERE EXISTS (SELECT FROM st_u WHERE st_u.ctid = '(0,1)' AND st_a.ctid <> st_u.ctid) AND id IN (SELECT id FROM st_u x WHERE x.tableoid = 'st_u1'::regclass);
CREATE VIEW st_v3 AS SELECT st_a.id, q.t, q.ctid AS c, x.xmax FROM st_a JOIN (SELECT id, tableoid AS t, ctid FROM st_u) q USING (id) LEFT JOIN st_u x ON x.id = st_a.id AND x.tableoid <> st_a.tableoid ORDER BY q.ctid;
CREATE MATERIALIZED VIEW st_m AS SELECT id FROM st_u WHERE cmin IS NOT NULL; CREATE VIEW st_v4 AS SELECT ctid AS c, id, tableoid::regclass AS t FROM st_m; CREATE VIEW st_v5 AS SELECT a.id FROM st_m a JOIN st_m b USING (id) WHERE b.tableoid = 'st_m'::regclass AND EXISTS (SELECT FROM st_m WHERE st_m.tableoid = a.tableoid);
CREATE RULE st_r1 AS ON DELETE TO st_a WHERE EXISTS (SELECT FROM st_u WHERE st_u.ctid = '(0,1)') DO INSTEAD NOTHING;
CREATE RULE st_r2 AS ON UPDATE TO st_a DO ALSO (INSERT INTO st_u SELECT id FROM st_a WHERE tableoid = 'st_a'::regclass AND ctid IS NOT NULL; DELETE FROM st_u WHERE st_u.ctid IS NULL);
CREATE POLICY st_p ON st_a USING (EXISTS (SELECT FROM st_u WHERE st_u.ctid = '(0,1)' AND st_u.id = st_a.id AND st_a.tableoid = st_u.tableoid) AND ctid IS NOT NULL) WITH CHECK (id IN (SELECT id FROM st_u WHERE xmin IS NOT NULL));
CREATE FUNCTION st_f1() RETURNS SETOF st_u LANGUAGE sql BEGIN ATOMIC SELECT * FROM st_u WHERE st_u.ctid = '(0,1)' AND tableoid = 'st_u1'::regclass; UPDATE st_u SET id = 3 WHERE ctid = '(0,9)' RETURNING st_u.id; END;
CREATE FUNCTION st_f2() RETURNS bigint LANGUAGE sql RETURN (SELECT count(*) FROM st_u WHERE xmax IS NOT NULL);
CREATE FUNCTION st_f3() RETURNS TABLE (t oid, o tid) LANGUAGE sql BEGIN ATOMIC INSERT INTO st_u VALUES (7) RETURNING tableoid, st_u.ctid; UPDATE st_u SET id = id WHERE false RETURNING st_u.tableoid, ctid; DELETE FROM st_u USING st_a WHERE st_a.ctid = st_u.ctid AND false RETURNING st_u.tableoid, st_a.ctid;
  MERGE INTO st_u USING st_a ON st_a.id = st_u.id AND st_u.tableoid <> 0 AND false WHEN MATCHED AND st_u.tableoid <> 1 THEN DELETE RETURNING st_u.tableoid, st_a.ctid; END;
CREATE VIEW st_shown AS SELECT 'view ' || c.relname AS what, pg_get_viewdef(c.oid) AS text FROM pg_class c WHERE relname ~ '^st_[vm]' UNION ALL SELECT 'rule ' || rulename, pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename ~ '^st_r'
  UNION ALL SELECT 'policy ' || policyname, concat_ws(' / ', qual, with_check) FROM pg_policies WHERE policyname ~ '^st_' UNION ALL SELECT 'function ' || proname, pg_get_functiondef(oid) FROM pg_proc WHERE proname ~ '^st_f\d';
SELECT * FROM st_shown ORDER BY 1;
-- Taken back: each made again from what is shown shows the same, also after a rename of what it reads.
CREATE TEMP TABLE st_was AS SELECT * FROM st_shown;
CREATE FUNCTION st_again() RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE x record; n text; q text;
BEGIN
  FOR x IN SELECT * FROM st_shown WHERE what !~ 'st_m$' ORDER BY what DESC LOOP
    n := split_part(x.what, ' ', 2);
    CASE split_part(x.what, ' ', 1)
      WHEN 'view' THEN EXECUTE 'DROP VIEW ' || n; EXECUTE 'CREATE VIEW ' || n || ' AS ' || x.text;
      WHEN 'rule' THEN EXECUTE 'DROP RULE ' || n || ' ON st_a'; EXECUTE x.text;
      WHEN 'function' THEN EXECUTE 'DROP FUNCTION ' || n; EXECUTE x.text;
      ELSE EXECUTE 'DROP POLICY ' || n || ' ON st_a'; EXECUTE 'CREATE POLICY ' || n || ' ON st_a USING ' || split_part(x.text, ' / ', 1) || ' WITH CHECK ' || split_part(x.text, ' / ', 2);
    END CASE;
    EXECUTE 'SELECT text FROM st_shown WHERE what = $1' INTO q USING x.what;
    RETURN NEXT x.what || CASE WHEN q = x.text THEN ' the same' ELSE ' DIFFERS: ' || coalesce(q, 'NULL') END;
  END LOOP;
END $$;
SELECT * FROM st_again();
ALTER TABLE st_u RENAME TO st_w; SELECT * FROM st_shown ORDER BY 1; SELECT * FROM st_again();
SELECT id, t FROM st_v1 ORDER BY 1; SELECT * FROM st_v2; SELECT id, t FROM st_v4 ORDER BY 1; SELECT * FROM st_v5 ORDER BY 1; ALTER MATERIALIZED VIEW st_m RENAME TO st_mm; SELECT * FROM st_shown WHERE what ~ 'st_v[45]' ORDER BY 1; SELECT id, t FROM st_v4 ORDER BY 1; ALTER MATERIALIZED VIEW st_mm RENAME TO st_m; DELETE FROM st_a; SELECT count(*) FROM st_a;
ALTER TABLE st_w RENAME TO st_u; SELECT s.what FROM st_shown s JOIN st_was w USING (what) WHERE s.text <> w.text;
DROP FUNCTION st_again(), st_f(), st_f1(), st_f2(), st_f3(), st_body(text, text); DROP TABLE st_was; DROP TABLE st_u, st_a CASCADE; DROP VIEW st_shown;
