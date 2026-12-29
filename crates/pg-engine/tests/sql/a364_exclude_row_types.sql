-- an exclusion constraint that reads an attribute of a row type is checked when that gets another type
CREATE TYPE xct AS (x int, y text);
CREATE TABLE xe (z text, EXCLUDE USING btree (((row(1, z)::xct).y) WITH =));
INSERT INTO xe VALUES ('10'), ('11');
ALTER TYPE xct ALTER ATTRIBUTE y TYPE varchar(1);
INSERT INTO xe VALUES ('10');
SELECT z FROM xe ORDER BY z;
DELETE FROM xe WHERE z = '11';
ALTER TYPE xct ALTER ATTRIBUTE y TYPE varchar(1);
INSERT INTO xe VALUES ('12');
INSERT INTO xe VALUES ('2');
SELECT z FROM xe ORDER BY z;
-- and one with a condition, below which the equal rows aren't
CREATE TABLE xw (a int, z text, EXCLUDE USING btree (((row(1, z)::xct).y) WITH =) WHERE (a > 0));
INSERT INTO xw VALUES (1, 'a'), (0, 'a'), (2, 'b');
ALTER TYPE xct ALTER ATTRIBUTE y TYPE char(1);
INSERT INTO xw VALUES (3, 'b');
SELECT * FROM xw ORDER BY a;
DROP TABLE xe, xw;
DROP TYPE xct;
