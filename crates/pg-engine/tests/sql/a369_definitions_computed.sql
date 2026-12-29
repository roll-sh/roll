-- When the expressions stored with a table are computed: a function in each notes its call. Commands that need no value of them
-- compute none.
CREATE SCHEMA a369_dc;
SET search_path = a369_dc;
CREATE SEQUENCE noted;
CREATE FUNCTION note() RETURNS bool LANGUAGE sql VOLATILE AS 'SELECT nextval(''a369_dc.noted'') > 0';
CREATE FUNCTION yes() RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a369_dc.note()';
CREATE FUNCTION yes_pl() RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN a369_dc.note(); END';
CREATE FUNCTION calls() RETURNS bool LANGUAGE plpgsql AS 'DECLARE n bool; BEGIN SELECT is_called INTO n FROM a369_dc.noted; PERFORM setval(''a369_dc.noted'', 1, false); RETURN n; END';
CREATE DOMAIN dom AS int CHECK (yes() AND yes_pl() AND VALUE > 0);
CREATE TABLE t (a int, b int DEFAULT CASE WHEN yes() AND yes_pl() THEN 1 END, c text, d dom, e int, g int GENERATED ALWAYS AS (CASE WHEN yes() AND yes_pl() THEN a END) STORED,
  CHECK (yes() AND yes_pl() AND a > 0));
CREATE INDEX ON t ((CASE WHEN yes() AND yes_pl() THEN a END));
CREATE INDEX ON t (a) WHERE yes() AND yes_pl() AND a > 0;
CREATE TRIGGER w BEFORE INSERT ON t FOR EACH ROW WHEN (yes() AND yes_pl() AND NEW.a > 5) EXECUTE FUNCTION suppress_redundant_updates_trigger();
CREATE TABLE p (a int, b int) PARTITION BY RANGE ((CASE WHEN yes() AND yes_pl() THEN a END));
CREATE TABLE other (id int, v text, w int);
CREATE TYPE comp AS (x int, y int);
INSERT INTO t (a, d) VALUES (1, 1);
INSERT INTO other VALUES (1, 'a', 1);
SELECT calls() IS NOT NULL;
-- Another table.
ALTER TABLE other ADD n int;
ALTER TABLE other DROP n;
ALTER TABLE other ALTER v TYPE varchar(9);
ALTER TABLE other ALTER w SET NOT NULL, ALTER w SET DEFAULT 4;
ALTER TABLE other ADD CHECK (w > 0), ADD PRIMARY KEY (id);
ALTER TABLE other SET (fillfactor = 90);
ALTER TYPE comp ALTER ATTRIBUTE y TYPE text;
CREATE VIEW vo AS SELECT * FROM other;
SELECT calls();
-- The table itself, nothing of it computed.
ALTER TABLE t ADD n int;
SELECT calls();
ALTER TABLE t ADD m int DEFAULT 4;
SELECT calls();
ALTER TABLE t DROP n;
SELECT calls();
ALTER TABLE t ALTER c TYPE varchar;
SELECT calls();
ALTER TABLE t ALTER e SET DEFAULT 5;
SELECT calls();
ALTER TABLE t ADD CHECK (a < 1000);
SELECT calls();
ALTER TABLE t SET (fillfactor = 90);
SELECT calls();
ALTER TABLE t ENABLE ROW LEVEL SECURITY;
SELECT calls();
ALTER TABLE p ADD c int;
SELECT calls();
CREATE VIEW vt AS SELECT * FROM t;
CREATE OR REPLACE VIEW vt AS SELECT * FROM t WHERE a > 0;
SELECT calls();
-- Computed.
INSERT INTO t (a, d) VALUES (2, 2);
SELECT calls();
ALTER TABLE t ADD CHECK (yes() AND a < 1000);
SELECT calls();
SELECT a, b, d, g, m FROM t ORDER BY a;
DROP SCHEMA a369_dc CASCADE;
