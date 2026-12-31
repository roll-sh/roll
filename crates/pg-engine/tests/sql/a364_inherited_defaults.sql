-- a column with a default in one parent and none in the other has the one's; two that differ are the child's to settle
CREATE TABLE d0 (a int, b text);
CREATE TABLE d11 (a int DEFAULT 11, b text);
CREATE TABLE d11q (a int DEFAULT '11', b text DEFAULT 'x');
CREATE TABLE d12 (a int DEFAULT 12);
CREATE TABLE k1 () INHERITS (d0, d11);
CREATE TABLE k2 () INHERITS (d11, d0);
CREATE TABLE k3 (a int) INHERITS (d0, d11, d0);
CREATE TABLE k3 (a int) INHERITS (d0, d11);
CREATE TABLE k4 () INHERITS (d11, d11q, d0);
CREATE TABLE k5 () INHERITS (d0, d11, d12);
CREATE TABLE k5 (a int DEFAULT 5) INHERITS (d0, d11, d12);
CREATE TABLE k6 (a int DEFAULT NULL) INHERITS (d0, d11);
CREATE SEQUENCE dq;
CREATE TABLE ds1 (a int DEFAULT nextval('dq'), t timestamptz DEFAULT now());
CREATE TABLE ds2 (a int DEFAULT nextval('dq'::regclass), t timestamptz DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE k7 () INHERITS (ds1, ds2);
CREATE TABLE k7 (t timestamptz DEFAULT 'epoch') INHERITS (ds1, ds2);
SELECT attrelid::regclass, attname, pg_get_expr(adbin, adrelid), attinhcount, attislocal
  FROM pg_attribute LEFT JOIN pg_attrdef ON adrelid = attrelid AND adnum = attnum
 WHERE attrelid IN (SELECT inhrelid FROM pg_inherits) AND attnum > 0 AND attrelid::regclass::text LIKE 'k_' ORDER BY 1, attnum;
INSERT INTO k1 DEFAULT VALUES RETURNING *;
INSERT INTO k3 DEFAULT VALUES RETURNING *;
INSERT INTO k4 DEFAULT VALUES RETURNING *;
INSERT INTO k6 DEFAULT VALUES RETURNING *;
-- the default doesn't leave with the parent it came from
ALTER TABLE k1 NO INHERIT d11;
DROP TABLE d11 CASCADE;
INSERT INTO k1 DEFAULT VALUES RETURNING *;
DROP TABLE d0, d11q, d12, ds1, ds2 CASCADE;
DROP TABLE IF EXISTS k1, k2, k3, k4, k5, k6, k7;
DROP SEQUENCE dq;
-- a constraint of the child's own takes its name before the parent's not-null one gets there
CREATE TABLE np (a int CONSTRAINT n NOT NULL, b int);
CREATE TABLE nq (b int CONSTRAINT n NOT NULL) INHERITS (np);
CREATE TABLE nr (CONSTRAINT n CHECK (b > 0)) INHERITS (np);
CREATE TABLE ns (b int CONSTRAINT n UNIQUE) INHERITS (np);
SELECT conrelid::regclass, conname, conislocal, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid::regclass::text IN ('nq', 'nr') ORDER BY 1::text, 2;
DROP TABLE np CASCADE;
