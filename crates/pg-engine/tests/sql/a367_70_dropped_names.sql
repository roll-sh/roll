-- An expression over a table that lost a column names its own columns in the node trees, and calls the function its column's type
-- picks, not the next column's.
CREATE FUNCTION a367_70_ov(int) RETURNS int IMMUTABLE LANGUAGE sql RETURN $1 + 1;
CREATE FUNCTION a367_70_ov(text) RETURNS int IMMUTABLE LANGUAGE sql RETURN -1;
CREATE TABLE a367_70_t(z int, a int, y date, b text, c int, g int GENERATED ALWAYS AS (a367_70_ov(a)) STORED, d int DEFAULT 4);
ALTER TABLE a367_70_t DROP z;
ALTER TABLE a367_70_t DROP y;
ALTER TABLE a367_70_t ADD CONSTRAINT c1 CHECK (a367_70_ov(a) > 2), ADD CONSTRAINT c2 CHECK (b <> 'q'), ADD CONSTRAINT c3 CHECK (c > a);
CREATE INDEX a367_70_i ON a367_70_t ((a367_70_ov(a))) WHERE c > 3;
CREATE POLICY p ON a367_70_t USING (a367_70_ov(a) > 2 AND b <> 'q');
CREATE FUNCTION a367_70_tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN new; END';
CREATE TRIGGER tr BEFORE INSERT ON a367_70_t FOR EACH ROW WHEN (a367_70_ov(new.a) > 2 AND new.c > 0) EXECUTE FUNCTION a367_70_tr();
SELECT conname, conkey, regexp_matches(conbin::text, ':varattno (\d+)', 'g') FROM pg_constraint WHERE conrelid = 'a367_70_t'::regclass AND contype = 'c' ORDER BY 1, 3;
SELECT regexp_matches(indexprs::text, ':varattno (\d+)', 'g'), regexp_matches(indpred::text, ':varattno (\d+)', 'g') FROM pg_index WHERE indrelid = 'a367_70_t'::regclass;
SELECT regexp_matches(polqual::text, ':varattno (\d+)', 'g') FROM pg_policy WHERE polrelid = 'a367_70_t'::regclass ORDER BY 1;
SELECT regexp_matches(tgqual::text, ':varattno (\d+)', 'g') FROM pg_trigger WHERE tgrelid = 'a367_70_t'::regclass ORDER BY 1;
INSERT INTO a367_70_t VALUES (5, 'x', 6) RETURNING *;
INSERT INTO a367_70_t VALUES (1, 'x', 6);
-- Nothing calls the one for text.
DROP FUNCTION a367_70_ov(text);
DROP FUNCTION a367_70_ov(int);
DROP TABLE a367_70_t;
DROP FUNCTION a367_70_ov(int), a367_70_tr();
