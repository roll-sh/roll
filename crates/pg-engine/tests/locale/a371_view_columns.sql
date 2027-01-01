-- What is written through a view, or watched by a rule or a trigger on one, goes by the collations of the view's columns; so do a check
-- option, a rule's NEW and a transition table.
CREATE DATABASE locale_vwc TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_vwc
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE t (k int PRIMARY KEY, c text COLLATE "C", i text COLLATE ci);
INSERT INTO t VALUES (1, 'a', 'a'), (2, 'B', 'B'), (3, 'c', 'c');
CREATE TABLE lg (w text, k int);
CREATE VIEW v AS SELECT * FROM t;
CREATE VIEW vv AS SELECT k, c AS d, i FROM v;
-- Writes through views, and a check option (declared_collation).
BEGIN;
UPDATE v SET k = k + 10 WHERE c < 'B' RETURNING k;
DELETE FROM vv WHERE d < 'B' RETURNING k;
DELETE FROM vv WHERE i = 'A' RETURNING k, i = 'A', d < 'B';
MERGE INTO v USING (VALUES (2), (3)) z(x) ON k = x WHEN MATCHED AND c < 'D' AND i = 'b' THEN DELETE RETURNING k;
INSERT INTO v SELECT * FROM t ON CONFLICT (k) DO UPDATE SET k = 30 WHERE v.i = 'C' AND NOT excluded.c < 'D' RETURNING k;
ROLLBACK;
CREATE VIEW co AS SELECT * FROM v WHERE c < 'B' WITH CHECK OPTION;
INSERT INTO co VALUES (4, 'a', 'a');
-- A computed column whose own source isn't a column of the view (ViewBase::scope_rel).
CREATE VIEW cv AS SELECT k, lower(i) AS li, coalesce(c, 'z') AS cz FROM t;
CREATE VIEW cc AS SELECT * FROM cv WHERE cz < 'B' WITH CHECK OPTION;
BEGIN;
UPDATE cv SET k = k WHERE li = 'A' RETURNING k;
DELETE FROM cv WHERE cz < 'B' OR li = 'B' RETURNING k;
MERGE INTO cv USING (VALUES (1), (3)) z(x) ON k = x WHEN MATCHED AND cz < 'B' THEN DELETE WHEN MATCHED AND li = 'C' THEN UPDATE SET k = 33 RETURNING k;
ROLLBACK;
UPDATE cc SET k = k RETURNING k;
-- A COLLATE written in the view is an implicit one outside (ViewBase::outside).
CREATE VIEW wc AS SELECT k, i, c COLLATE "default" AS d, i COLLATE "C" AS b, coalesce(c, 'z' COLLATE ci) AS ci FROM t;
BEGIN;
UPDATE wc SET k = k WHERE i = upper(d) RETURNING k;
UPDATE wc SET k = k WHERE d = 'A' COLLATE ci RETURNING k;
UPDATE wc SET k = k WHERE ci = 'A' RETURNING k;
DELETE FROM wc WHERE i < b;
ROLLBACK;
CREATE INDEX t_b ON t ((i COLLATE "C"));
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
EXPLAIN (COSTS OFF) UPDATE wc SET k = k WHERE b = 'B';
UPDATE wc SET k = k WHERE b = 'B' RETURNING k;
ROLLBACK;
-- Views with INSTEAD OF triggers, and rules on views (declared_collation).
CREATE VIEW dv AS SELECT DISTINCT * FROM t;
CREATE FUNCTION io() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO lg VALUES (TG_OP, OLD.k); RETURN NEW; END $$;
CREATE TRIGGER io INSTEAD OF UPDATE ON dv FOR EACH ROW EXECUTE FUNCTION io();
UPDATE dv SET k = 0 WHERE c < 'B' OR i = 'C';
CREATE RULE r AS ON DELETE TO dv DO INSTEAD INSERT INTO lg SELECT 'rule', old.k WHERE NOT old.c < 'B' AND old.i <> 'C';
DELETE FROM dv;
-- A domain's column under another collation than the domain's is of that one.
CREATE DOMAIN dc AS text COLLATE "C";
CREATE VIEW dd AS SELECT DISTINCT k, c::dc COLLATE "default" AS x, c::dc AS y FROM t;
CREATE RULE r AS ON DELETE TO dd DO INSTEAD INSERT INTO lg SELECT 'domain', old.k WHERE old.x < 'B' AND NOT old.y < 'B';
DELETE FROM dd;
DO $$ DECLARE x dd.x%TYPE := 'a'; y dd.y%TYPE := 'a'; r dd; BEGIN SELECT * INTO r FROM dd WHERE k = 1; RAISE NOTICE '% % % %', x < 'B', y < 'B', r.x < 'B', r.y < 'B'; END $$;
-- NEW in a rule's condition, on a table: the column's collation, not the assigned value's (as_column).
CREATE RULE n AS ON UPDATE TO t WHERE new.i = 'A' OR new.c < 'B' DO INSTEAD INSERT INTO lg VALUES ('new', new.k);
UPDATE t SET i = CASE k WHEN 1 THEN 'q' ELSE lower('A') END, c = 'a';
SELECT * FROM lg ORDER BY k, w COLLATE "C";
DROP RULE n ON t;
-- Transition tables (Enr::colls).
CREATE FUNCTION tt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE '%', (SELECT array_agg(c < 'B' OR i = 'C' ORDER BY k) FROM q); RETURN NULL; END $$;
CREATE TRIGGER tt AFTER UPDATE ON t REFERENCING NEW TABLE AS q FOR EACH STATEMENT EXECUTE FUNCTION tt();
UPDATE t SET k = k;
