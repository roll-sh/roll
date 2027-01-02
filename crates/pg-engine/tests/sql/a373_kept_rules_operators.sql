-- Operators with a polymorphic result in what a table prescribes for its rows, kept bound for the statements that come after: the
-- type they give is their operands', and follows each change of the function, the operator and the types between two statements.
CREATE TYPE pt AS (x int, y text);
CREATE FUNCTION pick_pl(a anyelement, b anyelement) RETURNS anyelement LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN coalesce(a, b); END';
CREATE FUNCTION pick_sql(a anyelement, b anyelement) RETURNS anyelement LANGUAGE sql IMMUTABLE AS 'SELECT coalesce($1, $2)';
CREATE FUNCTION wrap(a anyelement, b anyelement) RETURNS anyarray LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN ARRAY[a, b]; END';
CREATE OPERATOR ?! (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = pick_pl);
CREATE OPERATOR ?? (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = pick_sql);
CREATE OPERATOR ?+ (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = wrap);
CREATE DOMAIN small AS int CHECK ((VALUE ?? 0) < 50);
CREATE TABLE o (n serial, a int DEFAULT 7, b text DEFAULT 'def', p pt DEFAULT ROW(1, 'p')::pt, s small, g int GENERATED ALWAYS AS (a ?? -1) STORED,
  arr int[] DEFAULT ((random() * 0)::int ?+ 4), CHECK ((a ?! 1) > 0), CHECK ((p ?? ROW(1, 'q')::pt).x < 10), CHECK ((a ?+ 2)[1] <> 13));
CREATE INDEX o_i ON o ((a ?? 0), (b ?! 'none'));
CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE NOTICE ''when: %'', NEW.a; RETURN NEW; END';
CREATE TRIGGER w BEFORE INSERT ON o FOR EACH ROW WHEN ((NEW.a ?! 0) > 20) EXECUTE FUNCTION tr();
-- (Calls over constants alone in its defaults: such a table's rules are bound by each statement.)
CREATE TABLE oc (a int DEFAULT (NULL::int ?! 7), b text DEFAULT (NULL::text ?? 'def'), p pt DEFAULT (NULL::pt ?! ROW(1, 'p')::pt), arr int[] DEFAULT (3 ?+ 4));
INSERT INTO oc AS q1 DEFAULT VALUES RETURNING *;
INSERT INTO oc AS q2 DEFAULT VALUES RETURNING *;
INSERT INTO o AS q1 DEFAULT VALUES RETURNING *;
INSERT INTO o AS q2 (a) VALUES (21) RETURNING *;
INSERT INTO o AS q3 (a, s) VALUES (22, 49) RETURNING *;
INSERT INTO o AS q4 (a, s) VALUES (23, 50);
INSERT INTO o AS q5 (a) VALUES (-3);
INSERT INTO o AS q6 (a) VALUES (13);
INSERT INTO o AS q7 (p) VALUES (ROW(10, 'z'));
INSERT INTO o AS q8 (a, b) VALUES (NULL, NULL) RETURNING *;
-- the functions, in place
CREATE OR REPLACE FUNCTION pick_pl(a anyelement, b anyelement) RETURNS anyelement LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN coalesce(b, a); END';
INSERT INTO o AS q9 (a) VALUES (24) RETURNING *;
CREATE OR REPLACE FUNCTION pick_sql(a anyelement, b anyelement) RETURNS anyelement LANGUAGE sql IMMUTABLE AS 'SELECT coalesce($2, $1)';
INSERT INTO o AS q10 (a, s) VALUES (25, 49) RETURNING *;
INSERT INTO o AS q11 (a, p) VALUES (26, ROW(70, 'z')) RETURNING *;
CREATE OR REPLACE FUNCTION wrap(a anyelement, b anyelement) RETURNS anyarray LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN ARRAY[b, a]; END';
INSERT INTO o AS q12 (a) VALUES (13) RETURNING *;
INSERT INTO oc AS q3 DEFAULT VALUES RETURNING *;
-- the row type the result is of
ALTER TYPE pt ADD ATTRIBUTE z int;
INSERT INTO o AS q13 (a) VALUES (1) RETURNING p, (p).z;
INSERT INTO o AS q14 (a, p) VALUES (1, ROW(3, 'three', 33)) RETURNING p, (p).z;
ALTER TYPE pt RENAME ATTRIBUTE x TO first;
INSERT INTO o AS q15 (a) VALUES (1) RETURNING (p).first;
INSERT INTO oc AS q4 DEFAULT VALUES RETURNING *;
-- the column's own type: the same operator gives another
ALTER TABLE o DROP COLUMN g;
DROP INDEX o_i;
DROP TRIGGER w ON o;
ALTER TABLE o DROP CONSTRAINT o_a_check, DROP CONSTRAINT o_a_check1;
ALTER TABLE o ALTER a DROP DEFAULT, ALTER a TYPE bigint, ALTER a SET DEFAULT 5000000000, ADD CHECK ((a ?! 1::bigint) < 6000000000);
INSERT INTO o AS q16 (b) VALUES ('big') RETURNING a, b, pg_typeof(a);
INSERT INTO o AS q17 (b) VALUES ('big') RETURNING a, b, pg_typeof(a ?! 1::bigint);
INSERT INTO o AS q17b (a) VALUES (7000000000);
UPDATE o AS q18 SET b = DEFAULT, a = DEFAULT WHERE n = 1 RETURNING n, a, b;
-- a row changed by hstore's operator: a default of the table's own column type, a trigger's condition
CREATE EXTENSION hstore;
CREATE TABLE h (n serial, p pt DEFAULT (ROW(1, 'one', 1)::pt #= hstore('y', 'two')), CHECK ((p #= hstore('first', '5')).first = 5), CHECK ((p #= NULL::hstore).y <> 'bad'));
CREATE TRIGGER w BEFORE INSERT OR UPDATE ON h FOR EACH ROW WHEN ((NEW #= hstore('n', '9')).n = 9 AND NEW.n > 2) EXECUTE FUNCTION suppress_redundant_updates_trigger();
INSERT INTO h AS q1 DEFAULT VALUES RETURNING *;
INSERT INTO h AS q2 DEFAULT VALUES RETURNING *;
INSERT INTO h AS q3 (n, p) VALUES (0, ROW(2, 'bad', 2));
DROP TRIGGER w ON h;
INSERT INTO h AS q4 (p) VALUES (ROW(2, 'good', 2)) RETURNING *;
ALTER TYPE pt RENAME ATTRIBUTE y TO second;
INSERT INTO h AS q5 DEFAULT VALUES RETURNING *;
INSERT INTO h AS q6 (p) VALUES (ROW(2, 'bad', 2));
DROP TABLE o, oc, h; DROP EXTENSION hstore; DROP DOMAIN small; DROP TYPE pt CASCADE;
