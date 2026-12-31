-- Whose tableoid: the row's own table's, not the parent's, wherever an expression over a parent reads a member's row, and
-- wherever the member keeps its columns: policies, a view's condition and check option, a virtual generated column.
CREATE ROLE regress_mt_ann;
CREATE FUNCTION mt_try(VARIADIC what text[]) RETURNS TABLE(what_ text, answer text, left_ text) LANGUAGE plpgsql AS $$
BEGIN
  FOREACH what_ IN ARRAY what LOOP
    BEGIN
      EXECUTE what_; GET DIAGNOSTICS answer = ROW_COUNT;
      RESET ROLE;
      SELECT string_agg(concat_ws(' ', tableoid::regclass, id, g, v), ', ' ORDER BY id, v) INTO left_ FROM mt;
      RAISE EXCEPTION USING errcode = 'MT000';
    EXCEPTION WHEN SQLSTATE 'MT000' THEN NULL; WHEN OTHERS THEN answer := SQLSTATE || ' ' || SQLERRM; left_ := NULL;
    END;
    RETURN NEXT;
  END LOOP;
END $$;
SET client_min_messages = warning;
-- Partitions: one with more columns than the parent (dropped ones), in another order, under a level of its own.
CREATE TABLE mt(id int, g int, v int, UNIQUE (id, g)) PARTITION BY RANGE (g);
CREATE TABLE mt_m(q int, v int, id int, g int, UNIQUE (id, g)) PARTITION BY LIST (g); ALTER TABLE mt_m DROP q;
CREATE TABLE mt1(a int, g int, id int, b int, c int, v int, UNIQUE (id, g)); ALTER TABLE mt1 DROP a, DROP b, DROP c;
ALTER TABLE mt_m ATTACH PARTITION mt1 FOR VALUES IN (1, 2); ALTER TABLE mt ATTACH PARTITION mt_m FOR VALUES FROM (0) TO (5);
CREATE TABLE mt2 PARTITION OF mt FOR VALUES FROM (5) TO (99);
INSERT INTO mt VALUES (1, 1, 10), (2, 1, 20), (3, 7, 30);
ALTER TABLE mt ENABLE ROW LEVEL SECURITY; GRANT ALL ON mt TO regress_mt_ann; GRANT CREATE, USAGE ON SCHEMA public TO regress_mt_ann;
CREATE POLICY p ON mt USING (true) WITH CHECK (tableoid::regclass::text <> 'mt2' AND ctid IS NOT NULL);
SET ROLE regress_mt_ann;
SELECT * FROM mt_try('SET LOCAL ROLE regress_mt_ann; UPDATE mt SET v = v + 1', 'SET LOCAL ROLE regress_mt_ann; UPDATE mt SET v = v + 1 WHERE id = 1', 'SET LOCAL ROLE regress_mt_ann; UPDATE mt SET g = 8 WHERE id = 1',
  'SET LOCAL ROLE regress_mt_ann; INSERT INTO mt VALUES (5, 2, 5)', 'SET LOCAL ROLE regress_mt_ann; INSERT INTO mt VALUES (5, 8, 5)', 'SET LOCAL ROLE regress_mt_ann; INSERT INTO mt VALUES (3, 7, 5) ON CONFLICT (id, g) DO UPDATE SET v = 0',
  'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (1), (2)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5', 'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (1)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET g = 8',
  'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (3)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5');
RESET ROLE; DROP POLICY p ON mt; CREATE POLICY s ON mt FOR SELECT USING (true); CREATE POLICY p ON mt FOR UPDATE USING (tableoid = 'mt1'::regclass) WITH CHECK (true);
SELECT * FROM mt_try('SET LOCAL ROLE regress_mt_ann; UPDATE mt SET v = v + 1', 'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (1), (2)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5',
  'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (3)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5');
ALTER TABLE mt DISABLE ROW LEVEL SECURITY;
-- Views: the condition says which rows a write reaches, the check option which it may leave; straight, over another
-- view, a barrier, one with columns made of them, and a condition with a sub-select.
CREATE VIEW mw1 AS SELECT * FROM mt WHERE tableoid = 'mt1'::regclass WITH CHECK OPTION;
CREATE VIEW mw2 AS SELECT v, id, g FROM mt WHERE tableoid::regclass::text <> 'mt2' WITH CHECK OPTION;
CREATE VIEW mw3 WITH (security_barrier) AS SELECT * FROM mt WHERE EXISTS (SELECT FROM pg_class c WHERE c.oid = mt.tableoid AND c.relname <> 'mt2') WITH LOCAL CHECK OPTION;
CREATE VIEW mw4 AS SELECT id, g, v, tableoid::regclass::text AS part, tableoid AS o, ctid AS c FROM mt WHERE ctid <> '(9,9)';
CREATE VIEW mw5 AS SELECT id, part, v, g FROM mw4 WHERE part <> 'mt2' WITH CASCADED CHECK OPTION;
SELECT w, t.* FROM (VALUES ('mw1'), ('mw2'), ('mw3'), ('mw5')) x(w), mt_try(format('UPDATE %s SET v = v + 1', w), format('UPDATE %s SET g = 8 WHERE id = 1', w), format('INSERT INTO %s (id, g, v) VALUES (5, 2, 5)', w),
  format('INSERT INTO %s (id, g, v) VALUES (5, 8, 5)', w), format('INSERT INTO %s (id, g, v) VALUES (1, 1, 5) ON CONFLICT (id, g) DO UPDATE SET v = 0', w), format('INSERT INTO %s (id, g, v) VALUES (3, 7, 5) ON CONFLICT (id, g) DO UPDATE SET v = 0', w),
  format('DELETE FROM %s', w), format('MERGE INTO %1$s USING (VALUES (1), (3)) s(i) ON s.i = %1$s.id WHEN MATCHED THEN UPDATE SET v = 5', w), format('MERGE INTO %1$s USING (VALUES (1)) s(i) ON s.i = %1$s.id WHEN MATCHED THEN UPDATE SET g = 8', w)) t;
BEGIN; UPDATE mw4 SET v = 0 WHERE part = 'mt1' AND id = 1 RETURNING id, part, o::regclass, old.part, new.part; UPDATE mw4 SET g = 8 WHERE o = 'mt1'::regclass AND id = 2 RETURNING part, old.part, new.part;
INSERT INTO mw4 (id, g) VALUES (5, 2), (6, 8) RETURNING part, old.part, new.part; MERGE INTO mw4 USING (VALUES (3), (5)) s(i) ON s.i = id WHEN MATCHED AND part = 'mt2' THEN DELETE WHEN MATCHED THEN UPDATE SET v = 1 RETURNING merge_action(), mw4.id, part, old.part, new.part;
INSERT INTO mw5 (id, g) VALUES (1, 1) ON CONFLICT (id, g) DO UPDATE SET v = 9 WHERE mw5.part = 'mt1' RETURNING part; DELETE FROM mw5 RETURNING id, part; ROLLBACK;
INSERT INTO mw4 (id, o) VALUES (1, 1); UPDATE mw5 SET part = 'x';
DROP TABLE mt CASCADE;
-- Children with columns of their own, before and behind, and a parent whose dropped columns they lack.
CREATE TABLE mt_u(w1 int, w2 int); CREATE TABLE mt(a int, id int, g int, v int, b int); ALTER TABLE mt DROP a, DROP b;
CREATE TABLE mt1() INHERITS (mt); CREATE TABLE mt2(x int, y int) INHERITS (mt_u, mt); INSERT INTO mt1 VALUES (1, 1, 10); INSERT INTO mt2 (id, g, v) VALUES (3, 7, 30);
CREATE VIEW mw AS SELECT * FROM mt WHERE tableoid::regclass::text <> 'mt2' AND tableoid <> 0 WITH CHECK OPTION;
ALTER TABLE mt ENABLE ROW LEVEL SECURITY; GRANT ALL ON mt TO regress_mt_ann; CREATE POLICY p ON mt USING (true) WITH CHECK (tableoid = ANY ('{mt,mt1}'::regclass[]));
SELECT * FROM mt_try('SET LOCAL ROLE regress_mt_ann; UPDATE mt SET v = v + 1', 'SET LOCAL ROLE regress_mt_ann; UPDATE mt SET v = v + 1 WHERE id = 1', 'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (1)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5',
  'SET LOCAL ROLE regress_mt_ann; MERGE INTO mt USING (VALUES (3)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5', 'UPDATE mw SET v = v + 1', 'MERGE INTO mw USING (VALUES (1), (3)) s(i) ON s.i = id WHEN MATCHED THEN UPDATE SET v = 5', 'DELETE FROM mw');
DROP TABLE mt, mt_u CASCADE;
-- A virtual generated column: read through the parent, by a condition, a join, a group, RETURNING, a view.
CREATE TABLE mt(id int, g int, v int, s oid GENERATED ALWAYS AS (tableoid) VIRTUAL, w int GENERATED ALWAYS AS (v * 2) VIRTUAL) PARTITION BY RANGE (g);
CREATE TABLE mt1(x int, w int GENERATED ALWAYS AS (v * 2) VIRTUAL, v int, g int, id int, s oid GENERATED ALWAYS AS (tableoid) VIRTUAL); ALTER TABLE mt1 DROP x;
ALTER TABLE mt ATTACH PARTITION mt1 FOR VALUES FROM (0) TO (5); CREATE TABLE mt2 PARTITION OF mt FOR VALUES FROM (5) TO (99); INSERT INTO mt VALUES (1, 1, 10), (3, 7, 30);
CREATE VIEW mw AS SELECT * FROM mt WHERE s::regclass::text <> 'mt2' WITH CHECK OPTION;
SELECT id, s::regclass, w FROM mt ORDER BY id; SELECT id FROM mt WHERE s = 'mt1'::regclass; SELECT id, s::regclass FROM mw; SELECT id, (mt).s::regclass FROM mt ORDER BY id;
SELECT a.id, a.s::regclass, b.s::regclass FROM mt a JOIN mt b USING (id) ORDER BY 1; SELECT s::regclass, count(*) FROM mt GROUP BY s ORDER BY s::regclass::text; SELECT id FROM mt WHERE s = 'mt2'::regclass FOR UPDATE;
BEGIN; UPDATE mt SET v = v + 1 WHERE s = 'mt1'::regclass RETURNING id, v, w, s::regclass, old.s::regclass, new.s::regclass; UPDATE mt SET g = 8 WHERE id = 1 RETURNING s::regclass, old.s::regclass, new.s::regclass;
INSERT INTO mt (id, g, v) VALUES (5, 1, 1), (6, 8, 1) RETURNING id, s::regclass, w; MERGE INTO mt USING (VALUES (5), (3)) q(i) ON q.i = mt.id WHEN MATCHED AND s = 'mt1'::regclass THEN UPDATE SET v = 5 WHEN MATCHED THEN DELETE RETURNING merge_action(), mt.id, s::regclass; DELETE FROM mt RETURNING id, s::regclass; ROLLBACK;
SELECT * FROM mt_try('UPDATE mw SET v = 0', 'UPDATE mw SET g = 8', 'INSERT INTO mw (id, g, v) VALUES (7, 8, 1)', 'INSERT INTO mw (id, g, v) VALUES (7, 1, 1)');
DROP TABLE mt CASCADE;
-- Each text's own: a sub-select of a policy, a view, a function's body or the statement reads the system columns of what it
-- reads, whatever the statement around it, or its target, has.
CREATE TABLE mt(id int, v int, g int); INSERT INTO mt VALUES (1, 10), (2, 20); CREATE VIEW mw AS SELECT * FROM mt;
CREATE TABLE mu(id int); CREATE TABLE mu1() INHERITS (mu); INSERT INTO mu VALUES (1); INSERT INTO mu1 VALUES (2);
-- (A virtual column that reads it is on its own table: a scan of that has them, whatever the text says.)
CREATE TABLE ms(id int, s oid GENERATED ALWAYS AS (tableoid) VIRTUAL); CREATE TABLE ms1() INHERITS (ms); INSERT INTO ms VALUES (1); INSERT INTO ms1 VALUES (2);
CREATE VIEW mv AS SELECT id, tableoid::regclass::text AS p, ctid AS c FROM mu; CREATE FUNCTION mf() RETURNS bigint LANGUAGE sql STABLE AS $$SELECT count(*) FROM mu WHERE tableoid = 'mu1'::regclass$$;
CREATE TABLE mq AS TABLE mt; ALTER TABLE mq ENABLE ROW LEVEL SECURITY; GRANT ALL ON mq, mu, ms, mv TO regress_mt_ann;
SELECT t.* FROM (VALUES ('(SELECT max(id) FROM mu WHERE tableoid = ''mu1''::regclass)'), ('(SELECT max(id) FROM ms WHERE s = ''ms1''::regclass)'), ('(SELECT max(id) FROM mv WHERE p = ''mu1'' AND c IS NOT NULL)'), ('mf() * 2')) x(q),
  (VALUES ('mt'), ('mw')) y(w), mt_try(format('UPDATE %s SET v = %s', w, q), format('UPDATE %s SET v = 0 WHERE id = %s', w, q), format('DELETE FROM %s WHERE id = %s', w, q), format('INSERT INTO %s VALUES (3, %s)', w, q),
  format('MERGE INTO %1$s USING (VALUES (1), (5)) n(i) ON n.i = %1$s.id WHEN MATCHED THEN UPDATE SET v = %2$s WHEN NOT MATCHED THEN INSERT VALUES (i, %2$s)', w, q)) t;
BEGIN; UPDATE mt SET v = mf() RETURNING *; UPDATE mw SET v = (SELECT id FROM ms WHERE s = 'ms1'::regclass) RETURNING *, (SELECT p FROM mv WHERE id = 2); UPDATE mv SET id = id WHERE p = 'mu1' RETURNING id, (SELECT max(id) FROM mu WHERE tableoid = 'mu1'::regclass), (SELECT count(*) FROM mu WHERE ctid = '(0,1)'); DELETE FROM mt WHERE id = 1 RETURNING id, mf(), (SELECT s::regclass FROM ms WHERE id = 2);
INSERT INTO mt VALUES (3, 3) RETURNING old.id, new.id, mf(), (SELECT p FROM mv WHERE id = 2); MERGE INTO mt USING (VALUES (2), (5)) n(i) ON n.i = mt.id WHEN MATCHED THEN UPDATE SET v = (SELECT count(*) FROM mv WHERE p = 'mu1') WHEN NOT MATCHED THEN INSERT VALUES (i, mf()) RETURNING mt.*, mf(); ROLLBACK;
DELETE FROM mw USING mu WHERE mu.id = mw.id AND mu.tableoid = 'mu1'::regclass RETURNING mw.id, mu.tableoid::regclass; INSERT INTO mw VALUES (2, 20) RETURNING tableoid; INSERT INTO mv (id) VALUES (3) RETURNING tableoid; UPDATE mv SET id = 3 WHERE false RETURNING ctid; INSERT INTO mw VALUES (2, 20);
SELECT mt.id, (SELECT p FROM mv WHERE mv.id = mt.id), (SELECT s::regclass FROM ms WHERE ms.id = mt.id) FROM mt ORDER BY 1; SELECT mt.id, ms.s::regclass FROM mt JOIN ms USING (id) ORDER BY 1 FOR UPDATE OF mt;
EXPLAIN (VERBOSE, COSTS OFF) INSERT INTO mv (id) VALUES (3) RETURNING id, p; EXPLAIN (VERBOSE, COSTS OFF) INSERT INTO mu VALUES (3) RETURNING tableoid::regclass, old.ctid, new.id;
CREATE FUNCTION mt_policies(VARIADIC q text[]) RETURNS TABLE (at text, stmt int, got text) LANGUAGE plpgsql AS $$
DECLARE x text; s text; i int;
BEGIN
  FOREACH x IN ARRAY q LOOP
    EXECUTE 'CREATE POLICY p ON mq ' || x;
    i := 0;
    FOREACH s IN ARRAY ARRAY['UPDATE mq SET v = v + 1', 'UPDATE mq SET id = 1', 'INSERT INTO mq VALUES (1, 5)', 'INSERT INTO mq VALUES (2, 5)', 'DELETE FROM mq', 'MERGE INTO mq USING (VALUES (1), (2)) n(i) ON n.i = mq.id WHEN MATCHED THEN UPDATE SET v = 1'] LOOP
      i := i + 1; at := x; stmt := i;
      BEGIN
        SET LOCAL ROLE regress_mt_ann; EXECUTE s; GET DIAGNOSTICS got = ROW_COUNT; RAISE EXCEPTION USING ERRCODE = 'ZZ000', MESSAGE = got;
      EXCEPTION WHEN OTHERS THEN got := SQLSTATE || ' ' || SQLERRM;
      END;
      RETURN NEXT;
    END LOOP;
    DROP POLICY p ON mq;
  END LOOP;
END $$;
SELECT stmt, got, at FROM mt_policies('USING (EXISTS (SELECT FROM mu WHERE mu.tableoid = ''mu1''::regclass AND mu.id = mq.id))', 'USING (true) WITH CHECK (EXISTS (SELECT FROM ms WHERE ms.s = ''ms1''::regclass AND ms.id = mq.id))',
  'USING (EXISTS (SELECT FROM mv WHERE p = ''mu1'' AND mv.id = mq.id))', 'USING (mf() = 1 AND id = 2)', 'USING (EXISTS (SELECT FROM mu WHERE mu.ctid = ''(0,1)'' AND mu.id = mq.id) AND tableoid = ''mq''::regclass)');
CREATE TABLE mn(id int); INSERT INTO mn VALUES (2); GRANT SELECT ON mn TO regress_mt_ann; SELECT stmt, got, at FROM mt_policies('USING (EXISTS (SELECT FROM mn WHERE mn.ctid = ''(0,1)'' AND mn.id = mq.id))', 'USING (true) WITH CHECK (id IN (SELECT id FROM mn WHERE ctid = ''(0,1)''))');
CREATE POLICY r ON mq AS RESTRICTIVE USING (EXISTS (SELECT FROM mn WHERE mn.ctid = '(0,1)' AND mn.id = mq.id)); ALTER TABLE mn RENAME TO mm; SELECT stmt, got, at FROM mt_policies('USING (true)'); ALTER TABLE mm RENAME TO mn; DROP POLICY r ON mq;
-- (Two policies: the second reads its row's own after the first read another table.)
CREATE POLICY z ON mq USING (EXISTS (SELECT FROM mt WHERE mt.id = mq.id AND mt.id = 7)); GRANT SELECT ON mt TO regress_mt_ann; SELECT stmt, got, at FROM mt_policies('USING (tableoid = ''mq''::regclass AND ctid IS NOT NULL)');
CREATE VIEW mw2 AS SELECT id, v, (SELECT count(*) FROM mu WHERE mu.tableoid = 'mu1'::regclass AND mu.id = mt.id) AS n FROM mt WHERE id IN (SELECT id FROM mu WHERE tableoid = 'mu1'::regclass AND ctid = '(0,1)') WITH CHECK OPTION;
CREATE TABLE ml(id int, n bigint); CREATE RULE r AS ON UPDATE TO mt WHERE EXISTS (SELECT FROM mu WHERE ctid = '(0,1)' AND tableoid = 'mu1'::regclass) DO ALSO INSERT INTO ml SELECT old.id, (SELECT count(*) FROM mu WHERE tableoid = 'mu1'::regclass);
CREATE VIEW mw3 AS SELECT id, v FROM mt WHERE id IN (SELECT id FROM mu WHERE tableoid = 'mu1'::regclass AND ctid = '(0,1)') WITH CHECK OPTION;
BEGIN; UPDATE mw3 SET v = v + 5; UPDATE mw3 SET v = v + 1 WHERE id = (SELECT max(id) FROM mu WHERE tableoid = 'mu1'::regclass); SELECT * FROM ml; TABLE mt ORDER BY 1; ROLLBACK; DROP RULE r ON mt; DROP TABLE ml;
BEGIN; UPDATE mw2 SET v = v + 1 WHERE n = 1 RETURNING *; INSERT INTO mw2 (id, v) VALUES (2, 1) RETURNING *; DELETE FROM mw2 RETURNING *; ROLLBACK; INSERT INTO mw2 (id, v) VALUES (1, 1); UPDATE mw2 SET id = 1;
-- Over a table with rules the statement is rewritten with the views' conditions in it.
CREATE TABLE mr(q int, id int, g int, v int); ALTER TABLE mr DROP q; CREATE TABLE mr1(z int) INHERITS (mr); INSERT INTO mr(id, g, v) VALUES (1, 1, 11), (2, 2, 22); INSERT INTO mr1(id, g, v) VALUES (3, 1, 33), (4, 2, 44); CREATE TABLE ml(x int);
CREATE VIEW mr_o AS SELECT id, g, v FROM mr a WHERE a.tableoid <> 'mr1'::regclass AND a.g > 1 WITH CHECK OPTION; CREATE VIEW mr_c AS SELECT id, g, v FROM mr a WHERE a.ctid IS NOT NULL AND a.g > 1 WITH CHECK OPTION;
CREATE VIEW mr_1 AS SELECT id, g, v FROM mr WHERE tableoid = 'mr1'::regclass WITH CHECK OPTION; CREATE VIEW mr_b WITH (security_barrier) AS SELECT id, g, v FROM mr WHERE tableoid <> 'mr'::regclass; CREATE VIEW mr_2 AS SELECT id, v, g FROM mr_1 WHERE g > 1 WITH CHECK OPTION;
CREATE RULE u AS ON UPDATE TO mr DO ALSO INSERT INTO ml VALUES (old.id); CREATE RULE i AS ON INSERT TO mr DO ALSO INSERT INTO ml VALUES (new.id); CREATE RULE d AS ON DELETE TO mr DO ALSO INSERT INTO ml VALUES (-old.id);
SELECT w, t.what_, t.answer FROM (VALUES ('mr_o'), ('mr_c'), ('mr_1'), ('mr_b'), ('mr_2')) x(w), LATERAL (SELECT format(q, w) AS q FROM (VALUES ('UPDATE %s SET v = v + 1'), ('UPDATE %s SET g = 5 WHERE id > 2'), ('UPDATE %s SET g = 1'), ('INSERT INTO %s (id, g, v) VALUES (7, 7, 7)'), ('INSERT INTO %s (id, g, v) SELECT 8, 0, 8'), ('DELETE FROM %s WHERE v > 20')) y(q)) z, mt_try(z.q) t;
BEGIN; UPDATE mr_o SET v = v + 1 RETURNING *; UPDATE mr_1 SET v = v + 1 WHERE id IN (SELECT id FROM mu WHERE tableoid = 'mu1'::regclass) OR id = 3 RETURNING id, v; UPDATE mr_b SET v = 0; UPDATE mr_2 SET v = v + 1; DELETE FROM mr_c WHERE id = 4; SELECT tableoid::regclass, id, g, v FROM mr ORDER BY id; SELECT * FROM ml; ROLLBACK;
DROP TABLE mr, ml CASCADE;
DROP TABLE mt, mu, ms, mn, mq CASCADE; DROP FUNCTION mf(), mt_policies(text[]), mt_try(text[]); REVOKE ALL ON SCHEMA public FROM regress_mt_ann; DROP ROLE regress_mt_ann;
