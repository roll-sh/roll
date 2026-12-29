-- a CHECK or an index that gives the whole row to a function depends on none of its columns: ALTER TYPE leaves it as it is
CREATE TABLE wf(a int, b int);
CREATE FUNCTION wfn(wf) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1.a < 9';
ALTER TABLE wf ADD CHECK (wfn(wf));
INSERT INTO wf VALUES (1, 1);
ALTER TABLE wf ALTER a TYPE bigint USING 9;
SELECT * FROM wf;
INSERT INTO wf VALUES (9, 1);
INSERT INTO wf VALUES (3, 1);
SELECT pg_get_constraintdef(oid), conkey FROM pg_constraint WHERE conrelid = 'wf'::regclass;
CREATE INDEX wfi ON wf (wfn(wf), b) WHERE wf IS NOT NULL;
ALTER TABLE wf ALTER a TYPE numeric, ALTER b TYPE bigint USING b + 1;
SELECT pg_get_indexdef('wfi'::regclass);
SET enable_seqscan = off;
SELECT a, b FROM wf WHERE wfn(wf) AND wf IS NOT NULL ORDER BY a;
RESET enable_seqscan;
-- both the row and the column
ALTER TABLE wf DROP CONSTRAINT wf_check, ADD CONSTRAINT both_of CHECK (a < 20 AND wfn(wf) IS NOT NULL);
SELECT pg_get_constraintdef(oid), conkey FROM pg_constraint WHERE conrelid = 'wf'::regclass;
INSERT INTO wf VALUES (20, 1);
DROP TABLE wf CASCADE;
