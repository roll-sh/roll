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
DROP TABLE mt CASCADE; DROP FUNCTION mt_try(text[]); REVOKE ALL ON SCHEMA public FROM regress_mt_ann; DROP ROLE regress_mt_ann;
