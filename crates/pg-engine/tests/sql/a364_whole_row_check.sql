-- a CHECK on the whole row isn't asked again when a column gets another type: it depends on none of them
CREATE TABLE wr (a int, b int, c int);
ALTER TABLE wr DROP COLUMN c;
ALTER TABLE wr ADD CONSTRAINT w CHECK (wr::text NOT LIKE '%9%');
INSERT INTO wr VALUES (1, 1);
ALTER TABLE wr ALTER a TYPE bigint USING 9;
SELECT * FROM wr;
INSERT INTO wr VALUES (9, 2);
INSERT INTO wr VALUES (2, 2);
-- one that reads a column is, by its name, through the row, or in a function's argument
CREATE FUNCTION wr_low(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT true';
ALTER TABLE wr ADD CONSTRAINT f CHECK ((wr).b < 5), ADD CONSTRAINT g CHECK (wr_low(b));
ALTER TABLE wr ALTER b TYPE bigint USING 7;
ALTER TABLE wr DROP CONSTRAINT f;
CREATE OR REPLACE FUNCTION wr_low(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT false';
ALTER TABLE wr ALTER a TYPE int;
ALTER TABLE wr ALTER b TYPE smallint;
SELECT conname, conkey, pg_get_constraintdef(oid), convalidated FROM pg_constraint WHERE conrelid = 'wr'::regclass ORDER BY 1;
DROP TABLE wr;
DROP FUNCTION wr_low;
