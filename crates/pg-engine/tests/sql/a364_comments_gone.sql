-- Comments go with the constraints and indexes they are on: with the table, the domain, the column, the schema, or one by one.
CREATE SCHEMA cm; SET search_path = cm;
CREATE FUNCTION tgf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE FUNCTION left_() RETURNS SETOF text LANGUAGE sql AS $$ SELECT description FROM pg_description WHERE description LIKE 'zz%' ORDER BY 1 $$;
CREATE PROCEDURE mk() LANGUAGE plpgsql AS $$ BEGIN
CREATE TABLE f (a int PRIMARY KEY); CREATE TABLE t (a int, d int, e serial, CONSTRAINT c CHECK (a > 0), CONSTRAINT u UNIQUE (d), CONSTRAINT k FOREIGN KEY (d) REFERENCES f, CONSTRAINT nn NOT NULL a, CONSTRAINT x EXCLUDE USING btree (e WITH =));
CREATE INDEX ix ON t (a, d); CREATE STATISTICS st ON a, d FROM t; CREATE TRIGGER tr BEFORE INSERT OR UPDATE OF d ON t FOR EACH ROW EXECUTE FUNCTION tgf(); CREATE RULE ru AS ON DELETE TO t DO ALSO NOTHING; CREATE POLICY po ON t USING (d > 0); CREATE VIEW v AS SELECT d FROM t;
CREATE DOMAIN dm AS int CONSTRAINT dc CHECK (VALUE > 0) CONSTRAINT dn NOT NULL;
COMMENT ON CONSTRAINT c ON t IS 'zz c'; COMMENT ON CONSTRAINT u ON t IS 'zz u'; COMMENT ON CONSTRAINT k ON t IS 'zz k'; COMMENT ON CONSTRAINT nn ON t IS 'zz nn'; COMMENT ON CONSTRAINT x ON t IS 'zz x'; COMMENT ON INDEX u IS 'zz index u'; COMMENT ON INDEX ix IS 'zz ix'; COMMENT ON STATISTICS st IS 'zz st'; COMMENT ON TRIGGER tr ON t IS 'zz tr'; COMMENT ON RULE ru ON t IS 'zz ru'; COMMENT ON POLICY po ON t IS 'zz po'; COMMENT ON VIEW v IS 'zz v'; COMMENT ON COLUMN v.d IS 'zz v.d'; COMMENT ON COLUMN t.d IS 'zz t.d'; COMMENT ON SEQUENCE t_e_seq IS 'zz seq'; COMMENT ON TABLE t IS 'zz t';
COMMENT ON CONSTRAINT dc ON DOMAIN dm IS 'zz dc'; COMMENT ON CONSTRAINT dn ON DOMAIN dm IS 'zz dn'; COMMENT ON DOMAIN dm IS 'zz dm'; COMMENT ON TABLE f IS 'zz f'; END $$;
CREATE PROCEDURE rm() LANGUAGE sql AS 'DROP TABLE IF EXISTS t, f CASCADE; DROP DOMAIN IF EXISTS dm CASCADE';
SET client_min_messages = warning;
CALL mk(); CALL rm(); SELECT 'drop all' AS after, * FROM left_();
CALL mk(); ALTER TABLE t DROP COLUMN d CASCADE; SELECT 'drop column d' AS after, * FROM left_(); CALL rm(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CALL mk(); ALTER TABLE t DROP CONSTRAINT c, DROP CONSTRAINT u, DROP CONSTRAINT k, DROP CONSTRAINT x, ALTER a DROP NOT NULL; SELECT 'drop constraints' AS after, * FROM left_(); CALL rm(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CALL mk(); DROP TABLE f CASCADE; ALTER DOMAIN dm DROP CONSTRAINT dc; ALTER DOMAIN dm DROP NOT NULL; SELECT 'drop f, domain' AS after, * FROM left_(); CALL rm(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CALL mk(); ALTER TABLE t DROP COLUMN e; DROP VIEW v; DROP POLICY po ON t; DROP TRIGGER tr ON t; ALTER TABLE t ALTER d TYPE bigint, ALTER a TYPE bigint; SELECT 'types' AS after, * FROM left_(); CALL rm(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CALL mk(); DROP POLICY po ON t; DROP TRIGGER tr ON t; DROP RULE ru ON t; DROP STATISTICS st; DROP INDEX ix; DROP VIEW v; ALTER TABLE t DROP CONSTRAINT k, ADD CONSTRAINT k FOREIGN KEY (d) REFERENCES f; SELECT 'one by one' AS after, * FROM left_(); CALL rm(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CREATE SCHEMA cmq; SET search_path = cmq, cm; CALL mk(); SET search_path = cm; DROP SCHEMA cmq CASCADE; SELECT 'schema' AS after, * FROM left_(); DELETE FROM pg_description WHERE description LIKE 'zz%';
CREATE TABLE p (a int, b int, CONSTRAINT pc CHECK (a > 0)) PARTITION BY RANGE (a); CREATE TABLE p1 PARTITION OF p DEFAULT; COMMENT ON CONSTRAINT pc ON p IS 'zz pc'; COMMENT ON CONSTRAINT pc ON p1 IS 'zz p1 pc'; ALTER TABLE p DROP CONSTRAINT pc; SELECT 'partitioned' AS after, * FROM left_();
RESET client_min_messages; RESET search_path; DROP SCHEMA cm CASCADE;
