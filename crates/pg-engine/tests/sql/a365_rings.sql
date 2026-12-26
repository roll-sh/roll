-- Definitions that come back to themselves, which anybody may write: a write through a view over itself, rules, policies, functions, defaults, triggers, procedures. An error each, and a server that goes on.
-- (An error at the stack's end has a line of CONTEXT for each call: only its code and message.)
CREATE FUNCTION public.a365rg_tried(text) RETURNS text LANGUAGE plpgsql AS 'BEGIN EXECUTE $1; RETURN ''ran''; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || '' '' || SQLERRM; END';
-- self-update
CREATE SCHEMA a365rg_self_update; SET search_path = a365rg_self_update;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; SELECT * FROM v; UPDATE v SET k = 1; UPDATE v SET k = 1 WHERE k = 2 RETURNING *; EXPLAIN UPDATE v SET k = 1;
SET client_min_messages = error; DROP SCHEMA a365rg_self_update CASCADE; RESET client_min_messages;
-- self-insert
CREATE SCHEMA a365rg_self_insert; SET search_path = a365rg_self_insert;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; INSERT INTO v VALUES (1, 2); INSERT INTO v SELECT 1, 2; INSERT INTO v DEFAULT VALUES; INSERT INTO v VALUES (1, 2) ON CONFLICT DO NOTHING; INSERT INTO v VALUES (1, 2) ON CONFLICT (k) DO UPDATE SET s = 1; PREPARE p AS INSERT INTO v VALUES ($1, 2); COPY v FROM stdin;
1
\.
 COPY v TO stdout; COPY (SELECT * FROM v) TO stdout;
SET client_min_messages = error; DROP SCHEMA a365rg_self_insert CASCADE; RESET client_min_messages;
-- self-delete
CREATE SCHEMA a365rg_self_delete; SET search_path = a365rg_self_delete;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; DELETE FROM v; DELETE FROM v USING a WHERE a.k = v.k; TRUNCATE v;
SET client_min_messages = error; DROP SCHEMA a365rg_self_delete CASCADE; RESET client_min_messages;
-- self-merge
CREATE SCHEMA a365rg_self_merge; SET search_path = a365rg_self_merge;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; MERGE INTO v USING (VALUES (1)) x (i) ON v.k = x.i WHEN MATCHED THEN DELETE; MERGE INTO v USING (VALUES (1)) x (i) ON v.k = x.i WHEN NOT MATCHED THEN INSERT VALUES (1, 2); MERGE INTO v USING (VALUES (1)) x (i) ON v.k = x.i WHEN MATCHED THEN UPDATE SET s = 1; MERGE INTO v USING (VALUES (1)) x (i) ON v.k = x.i WHEN MATCHED THEN DO NOTHING; MERGE INTO a USING v ON v.k = a.k WHEN MATCHED THEN DELETE;
SET client_min_messages = error; DROP SCHEMA a365rg_self_merge CASCADE; RESET client_min_messages;
-- self-info
CREATE SCHEMA a365rg_self_info; SET search_path = a365rg_self_info;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; SELECT table_name, is_updatable, is_insertable_into, check_option FROM information_schema.views WHERE table_schema = 'a365rg_self_info'; SELECT is_updatable FROM information_schema.columns WHERE table_name = 'v' AND table_schema = 'a365rg_self_info'; SELECT is_insertable_into FROM information_schema.tables WHERE table_name = 'v' AND table_schema = 'a365rg_self_info'; SELECT pg_relation_is_updatable('v', false), pg_relation_is_updatable('v', true), pg_column_is_updatable('v', 1::int2, false); SELECT pg_get_viewdef('v');
SET client_min_messages = error; DROP SCHEMA a365rg_self_info CASCADE; RESET client_min_messages;
-- self-ddl
CREATE SCHEMA a365rg_self_ddl; SET search_path = a365rg_self_ddl;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM v; ALTER VIEW v ALTER k SET DEFAULT 3; INSERT INTO v (s) VALUES (1); ALTER VIEW v RENAME s TO t; ALTER VIEW v SET (security_invoker = true); UPDATE v SET k = 1; ALTER VIEW v SET (check_option = cascaded); UPDATE v SET k = 1; GRANT SELECT ON v TO PUBLIC; CREATE VIEW w AS SELECT * FROM v; CREATE MATERIALIZED VIEW mw AS SELECT * FROM v; CREATE TABLE cw AS SELECT * FROM v; CREATE TABLE lw (LIKE v); LOCK TABLE v; COMMENT ON VIEW v IS 'x'; ALTER TABLE a RENAME TO b; DROP TABLE b; DROP VIEW v; DROP VIEW v CASCADE;
SET client_min_messages = error; DROP SCHEMA a365rg_self_ddl CASCADE; RESET client_min_messages;
-- self-security
CREATE SCHEMA a365rg_self_security; SET search_path = a365rg_self_security;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v WITH (security_barrier, security_invoker) AS SELECT k, s FROM v WHERE k > 0 WITH LOCAL CHECK OPTION; UPDATE v SET k = 1; INSERT INTO v VALUES (1, 1); CREATE OR REPLACE VIEW v AS SELECT k, s FROM v WHERE k IN (SELECT k FROM v); SELECT * FROM v; UPDATE v SET k = 1; DELETE FROM v;
SET client_min_messages = error; DROP SCHEMA a365rg_self_security CASCADE; RESET client_min_messages;
-- self-sub
CREATE SCHEMA a365rg_self_sub; SET search_path = a365rg_self_sub;
CREATE TABLE a (k int, s int); CREATE VIEW v AS SELECT k, s FROM a; CREATE OR REPLACE VIEW v AS SELECT k, s FROM a WHERE k IN (SELECT k FROM v); SELECT * FROM v; UPDATE v SET k = 1; DELETE FROM v; SELECT pg_relation_is_updatable('v', false);
SET client_min_messages = error; DROP SCHEMA a365rg_self_sub CASCADE; RESET client_min_messages;
-- two
CREATE SCHEMA a365rg_two; SET search_path = a365rg_two;
CREATE TABLE a (k int); CREATE VIEW v AS SELECT k FROM a; CREATE VIEW w AS SELECT k FROM v; CREATE OR REPLACE VIEW v AS SELECT k FROM w; SELECT * FROM v; SELECT * FROM w; UPDATE v SET k = 1; UPDATE w SET k = 1; INSERT INTO v VALUES (1); INSERT INTO w VALUES (1); DELETE FROM v; DELETE FROM w; MERGE INTO w USING (VALUES (1)) x (i) ON w.k = x.i WHEN MATCHED THEN DELETE; SELECT table_name, is_updatable, is_insertable_into FROM information_schema.views WHERE table_schema = 'a365rg_two' ORDER BY 1; LOCK v; COPY v FROM stdin;
1
\.

SET client_min_messages = error; DROP SCHEMA a365rg_two CASCADE; RESET client_min_messages;
-- three
CREATE SCHEMA a365rg_three; SET search_path = a365rg_three;
CREATE TABLE a (k int); CREATE VIEW v1 AS SELECT k FROM a; CREATE VIEW v2 AS SELECT k FROM v1; CREATE VIEW v3 AS SELECT k FROM v2; CREATE OR REPLACE VIEW v1 AS SELECT k FROM v3; CREATE VIEW top AS SELECT k FROM v2; SELECT * FROM top; UPDATE top SET k = 1; UPDATE v3 SET k = 1; INSERT INTO v2 VALUES (1); DELETE FROM v1; SELECT pg_relation_is_updatable('top', true);
SET client_min_messages = error; DROP SCHEMA a365rg_three CASCADE; RESET client_min_messages;
-- temp-seq
CREATE SCHEMA a365rg_temp_seq; SET search_path = a365rg_temp_seq;
CREATE SEQUENCE d; CREATE TEMP VIEW d AS TABLE d; SELECT * FROM d; UPDATE d SET last_value = 2; INSERT INTO d DEFAULT VALUES; SELECT nextval('d'); DROP VIEW d;
SET client_min_messages = error; DROP SCHEMA a365rg_temp_seq CASCADE; RESET client_min_messages;
-- temp-table
CREATE SCHEMA a365rg_temp_table; SET search_path = a365rg_temp_table;
CREATE TABLE d (k int); CREATE TEMP VIEW d AS TABLE d; UPDATE d SET k = 2; SELECT * FROM d; CREATE OR REPLACE TEMP VIEW d AS TABLE pg_temp.d; UPDATE d SET k = 2; SELECT * FROM d; DROP VIEW pg_temp.d;
SET client_min_messages = error; DROP SCHEMA a365rg_temp_table CASCADE; RESET client_min_messages;
-- rename-ring
CREATE SCHEMA a365rg_rename_ring; SET search_path = a365rg_rename_ring;
CREATE TABLE a (k int); CREATE VIEW v AS SELECT k FROM a; CREATE VIEW w AS SELECT k FROM v; ALTER VIEW v RENAME TO x; ALTER VIEW w RENAME TO v; UPDATE v SET k = 1; SELECT * FROM v;
SET client_min_messages = error; DROP SCHEMA a365rg_rename_ring CASCADE; RESET client_min_messages;
-- rule-self
CREATE SCHEMA a365rg_rule_self; SET search_path = a365rg_rule_self;
CREATE TABLE a (k int); CREATE VIEW v AS SELECT k FROM a; CREATE RULE r AS ON UPDATE TO v DO INSTEAD UPDATE v SET k = NEW.k; CREATE RULE i AS ON INSERT TO v DO INSTEAD INSERT INTO v VALUES (NEW.k); CREATE RULE d AS ON DELETE TO v DO ALSO DELETE FROM v WHERE k = OLD.k; UPDATE v SET k = 1; INSERT INTO v VALUES (1); DELETE FROM v;
SET client_min_messages = error; DROP SCHEMA a365rg_rule_self CASCADE; RESET client_min_messages;
-- rule-table
CREATE SCHEMA a365rg_rule_table; SET search_path = a365rg_rule_table;
CREATE TABLE a (k int); INSERT INTO a VALUES (1); CREATE RULE r AS ON UPDATE TO a DO ALSO UPDATE a SET k = NEW.k; CREATE RULE i AS ON INSERT TO a DO ALSO INSERT INTO a VALUES (NEW.k + 1); CREATE RULE d AS ON DELETE TO a DO INSTEAD DELETE FROM a; UPDATE a SET k = 1; INSERT INTO a VALUES (1); DELETE FROM a; CREATE VIEW v AS SELECT * FROM a; UPDATE v SET k = 2; INSERT INTO v VALUES (1); DELETE FROM v;
SET client_min_messages = error; DROP SCHEMA a365rg_rule_table CASCADE; RESET client_min_messages;
-- rule-two
CREATE SCHEMA a365rg_rule_two; SET search_path = a365rg_rule_two;
CREATE TABLE a (k int); CREATE TABLE b (k int); INSERT INTO a VALUES (1); CREATE RULE r AS ON UPDATE TO a DO ALSO UPDATE b SET k = NEW.k; CREATE RULE r AS ON UPDATE TO b DO ALSO UPDATE a SET k = NEW.k; UPDATE a SET k = 1; UPDATE b SET k = 1; CREATE VIEW v AS SELECT * FROM a; UPDATE v SET k = 1; CREATE RULE x AS ON DELETE TO a DO INSTEAD UPDATE v SET k = 0; DELETE FROM a; DELETE FROM v;
SET client_min_messages = error; DROP SCHEMA a365rg_rule_two CASCADE; RESET client_min_messages;
-- rule-view-mix
CREATE SCHEMA a365rg_rule_view_mix; SET search_path = a365rg_rule_view_mix;
CREATE TABLE a (k int); CREATE VIEW v AS SELECT k FROM a; CREATE VIEW w AS SELECT k FROM v; CREATE RULE r AS ON UPDATE TO a DO ALSO UPDATE w SET k = NEW.k; UPDATE w SET k = 1; UPDATE v SET k = 1; UPDATE a SET k = 1; CREATE RULE i AS ON INSERT TO v DO INSTEAD INSERT INTO w VALUES (NEW.k); INSERT INTO w VALUES (1); INSERT INTO v VALUES (1);
SET client_min_messages = error; DROP SCHEMA a365rg_rule_view_mix CASCADE; RESET client_min_messages;
-- rule-with-self-view
CREATE SCHEMA a365rg_rule_with_self_view; SET search_path = a365rg_rule_with_self_view;
CREATE TABLE a (k int); CREATE TABLE t (k int); INSERT INTO t VALUES (1); CREATE VIEW v AS SELECT k FROM a; CREATE OR REPLACE VIEW v AS SELECT k FROM v; CREATE RULE r AS ON DELETE TO t DO ALSO DELETE FROM v; DELETE FROM t; CREATE RULE r2 AS ON UPDATE TO t DO ALSO SELECT * FROM v; UPDATE t SET k = 2; CREATE RULE rr AS ON UPDATE TO v DO INSTEAD NOTHING; UPDATE v SET k = 1; CREATE RULE ri AS ON INSERT TO v DO INSTEAD INSERT INTO t VALUES (NEW.k); INSERT INTO v VALUES (5); SELECT * FROM t; CREATE RULE rd AS ON DELETE TO v DO INSTEAD DELETE FROM t WHERE k = OLD.k; DELETE FROM v; CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; DROP RULE rr ON v; CREATE TRIGGER z INSTEAD OF UPDATE ON v FOR EACH ROW EXECUTE FUNCTION tf(); UPDATE v SET k = 1;
SET client_min_messages = error; DROP SCHEMA a365rg_rule_with_self_view CASCADE; RESET client_min_messages;
-- policy-self
CREATE SCHEMA a365rg_policy_self; SET search_path = a365rg_policy_self;
CREATE ROLE a365rg_u; GRANT ALL ON SCHEMA a365rg_policy_self TO a365rg_u; SET ROLE a365rg_u; CREATE TABLE a (k int); ALTER TABLE a ENABLE ROW LEVEL SECURITY; ALTER TABLE a FORCE ROW LEVEL SECURITY; CREATE POLICY p ON a USING (k IN (SELECT k FROM a)); SELECT * FROM a; UPDATE a SET k = 1; INSERT INTO a VALUES (1); DELETE FROM a; CREATE VIEW v AS SELECT * FROM a; SELECT * FROM v; UPDATE v SET k = 1; RESET ROLE; DROP OWNED BY a365rg_u CASCADE; DROP ROLE a365rg_u;
SET client_min_messages = error; DROP SCHEMA a365rg_policy_self CASCADE; RESET client_min_messages;
-- policy-two
CREATE SCHEMA a365rg_policy_two; SET search_path = a365rg_policy_two;
CREATE ROLE a365rg_u; GRANT ALL ON SCHEMA a365rg_policy_two TO a365rg_u; SET ROLE a365rg_u; CREATE TABLE a (k int); CREATE TABLE b (k int); ALTER TABLE a ENABLE ROW LEVEL SECURITY; ALTER TABLE a FORCE ROW LEVEL SECURITY; ALTER TABLE b ENABLE ROW LEVEL SECURITY; ALTER TABLE b FORCE ROW LEVEL SECURITY; CREATE VIEW vb AS SELECT * FROM b; CREATE POLICY p ON a USING (k IN (SELECT k FROM vb)); CREATE POLICY p ON b USING (EXISTS (SELECT FROM a)); SELECT * FROM a; UPDATE b SET k = 1; INSERT INTO a VALUES (1); DELETE FROM vb; CREATE VIEW va AS SELECT * FROM a; CREATE OR REPLACE VIEW va AS SELECT * FROM va; ALTER POLICY p ON b USING (EXISTS (SELECT FROM va)); SELECT * FROM b; UPDATE b SET k = 1; RESET ROLE; DROP OWNED BY a365rg_u CASCADE; DROP ROLE a365rg_u;
SET client_min_messages = error; DROP SCHEMA a365rg_policy_two CASCADE; RESET client_min_messages;
-- fn-inline-set
CREATE SCHEMA a365rg_fn_inline_set; SET search_path = a365rg_fn_inline_set;
CREATE FUNCTION s(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT $1'; CREATE OR REPLACE FUNCTION s(int) RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT * FROM s($1)'; SELECT public.a365rg_tried($$SELECT * FROM s(1)$$); SELECT public.a365rg_tried($$SELECT s(1)$$); CREATE VIEW v AS SELECT * FROM s(1); SELECT public.a365rg_tried($$SELECT * FROM v$$);
SET client_min_messages = error; DROP SCHEMA a365rg_fn_inline_set CASCADE; RESET client_min_messages;
-- default-ring
CREATE SCHEMA a365rg_default_ring; SET search_path = a365rg_default_ring;
CREATE TABLE t (a int, b int); CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'INSERT INTO t (b) VALUES (1) RETURNING a'; ALTER TABLE t ALTER a SET DEFAULT f(); SELECT public.a365rg_tried($$INSERT INTO t (b) VALUES (1)$$); SELECT public.a365rg_tried($$INSERT INTO t DEFAULT VALUES$$); CREATE FUNCTION g() RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO t (b) VALUES (1); RETURN 1; END'; ALTER TABLE t ALTER a SET DEFAULT g(); SELECT public.a365rg_tried($$INSERT INTO t (b) VALUES (1)$$);
SET client_min_messages = error; DROP SCHEMA a365rg_default_ring CASCADE; RESET client_min_messages;
-- check-ring
CREATE SCHEMA a365rg_check_ring; SET search_path = a365rg_check_ring;
CREATE TABLE t (a int); CREATE FUNCTION f(int) RETURNS bool LANGUAGE plpgsql AS 'BEGIN INSERT INTO t VALUES ($1 + 1); RETURN true; END'; ALTER TABLE t ADD CHECK (f(a)); SELECT public.a365rg_tried($$INSERT INTO t VALUES (1)$$); CREATE TABLE g (a int); CREATE FUNCTION gg(g) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1'; ALTER TABLE g ADD b int GENERATED ALWAYS AS (gg(g)) STORED; ALTER TABLE g ADD c int; CREATE FUNCTION g3(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN INSERT INTO g VALUES (1); RETURN 1; END'; ALTER TABLE g ADD d int GENERATED ALWAYS AS (g3(a)) STORED; INSERT INTO g VALUES (1); ALTER TABLE g ADD e int GENERATED ALWAYS AS (e + 1) STORED; ALTER TABLE g ADD h int GENERATED ALWAYS AS (d + 1) STORED;
SET client_min_messages = error; DROP SCHEMA a365rg_check_ring CASCADE; RESET client_min_messages;
-- trigger-ring
CREATE SCHEMA a365rg_trigger_ring; SET search_path = a365rg_trigger_ring;
CREATE TABLE t (a int); CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO t VALUES (NEW.a + 1); RETURN NEW; END'; CREATE TRIGGER z BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f(); SELECT public.a365rg_tried($$INSERT INTO t VALUES (1)$$); DROP TRIGGER z ON t; CREATE TRIGGER z AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f(); SELECT public.a365rg_tried($$INSERT INTO t VALUES (1)$$);
SET client_min_messages = error; DROP SCHEMA a365rg_trigger_ring CASCADE; RESET client_min_messages;
-- cursor-self
CREATE SCHEMA a365rg_cursor_self; SET search_path = a365rg_cursor_self;
CREATE FUNCTION f() RETURNS SETOF int LANGUAGE plpgsql AS 'BEGIN RETURN QUERY SELECT f(); END'; SELECT public.a365rg_tried($$SELECT f()$$); SELECT public.a365rg_tried($$SELECT * FROM f()$$); CREATE PROCEDURE pr() LANGUAGE plpgsql AS 'BEGIN CALL pr(); END'; SELECT public.a365rg_tried($$CALL pr()$$); CREATE PROCEDURE ps() LANGUAGE sql AS 'CALL ps()'; SELECT public.a365rg_tried($$CALL ps()$$); SELECT public.a365rg_tried($$DO 'BEGIN CALL ps(); END'$$);
SET client_min_messages = error; DROP SCHEMA a365rg_cursor_self CASCADE; RESET client_min_messages;
DROP FUNCTION public.a365rg_tried(text);
