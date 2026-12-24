-- ALTER TYPE that leaves the rows alone still builds an index with an expression or a predicate over the
-- column again: the function can be another for the new type, or one replaced since.
CREATE SCHEMA a365_ati; SET search_path = a365_ati;
CREATE FUNCTION f(varchar) RETURNS text IMMUTABLE LANGUAGE sql AS $$ SELECT 'vc:' || $1 $$;
CREATE FUNCTION f(text) RETURNS text IMMUTABLE LANGUAGE sql AS $$ SELECT 'tx:' || $1 $$;
CREATE FUNCTION p(varchar) RETURNS bool IMMUTABLE LANGUAGE sql AS $$ SELECT $1 > 'a3' $$;
CREATE FUNCTION p(text) RETURNS bool IMMUTABLE LANGUAGE sql AS $$ SELECT $1 <= 'a3' $$;
CREATE TABLE t (id int, v varchar(20));
INSERT INTO t SELECT g, 'a' || g FROM generate_series(1, 9) g;
CREATE INDEX i ON t (f(v));
CREATE INDEX j ON t (id) WHERE p(v);
ALTER TABLE t ALTER v TYPE text;
SELECT pg_get_indexdef('i'::regclass), pg_get_indexdef('j'::regclass);
SET enable_seqscan = off;
SELECT id FROM t WHERE f(v) = 'tx:a7';
SELECT id FROM t WHERE f(v) = 'vc:a7';
SELECT id FROM t WHERE p(v) ORDER BY id;
-- The same type again.
CREATE FUNCTION g(int) RETURNS int IMMUTABLE LANGUAGE sql AS $$ SELECT $1 $$;
CREATE TABLE u (id int, v int);
INSERT INTO u SELECT g, g FROM generate_series(1, 9) g;
CREATE UNIQUE INDEX k ON u (g(v));
CREATE OR REPLACE FUNCTION g(int) RETURNS int IMMUTABLE LANGUAGE sql AS $$ SELECT -$1 $$;
ALTER TABLE u ALTER v TYPE int;
SELECT id FROM u WHERE g(v) = -7;
SELECT id FROM u WHERE g(v) = 7;
CREATE OR REPLACE FUNCTION g(int) RETURNS int IMMUTABLE LANGUAGE sql AS $$ SELECT 1 $$;
DO $$ BEGIN ALTER TABLE u ALTER v TYPE int; EXCEPTION WHEN unique_violation THEN RAISE NOTICE '%', SQLERRM; END $$;
-- Another collation sorts its index anew.
CREATE TABLE c (id int, v text COLLATE "en-x-icu");
INSERT INTO c VALUES (1, 'a'), (2, 'B'), (3, 'c'), (4, 'D'), (5, 'e');
CREATE INDEX ci ON c (v);
ALTER TABLE c ALTER v TYPE text COLLATE "C";
SELECT id, v FROM c ORDER BY v;
SELECT id, v FROM c WHERE v > 'C' ORDER BY v;
SELECT id FROM c WHERE v = 'B';
RESET enable_seqscan;
-- A partitioned table has no rows: USING isn't evaluated over one of its own.
CREATE TABLE pt (id int, o int NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (100);
ALTER TABLE pt ADD c int DEFAULT 5;
ALTER TABLE pt ALTER c TYPE int8 USING 1 / (c - 5);
CREATE FUNCTION nn(int, int8) RETURNS int8 LANGUAGE plpgsql AS $$ BEGIN IF $1 IS NULL THEN RAISE EXCEPTION 'null o'; END IF; RETURN $1 * $2; END $$;
INSERT INTO pt SELECT g, g, 3 FROM generate_series(1, 3) g;
ALTER TABLE pt ADD d int DEFAULT 5;
UPDATE pt SET d = NULL WHERE id = 2;
ALTER TABLE pt ALTER d TYPE int8 USING nn(o, d);
SELECT * FROM pt ORDER BY id;
-- Only a plain table keeps what rows from before a column was added show.
SELECT attrelid::regclass, attname, atthasmissing, attmissingval FROM pg_attribute WHERE attrelid IN ('pt'::regclass, 'pt1'::regclass) AND attnum > 2 ORDER BY 1, attnum;
CREATE FOREIGN DATA WRAPPER a365_dummy;
CREATE SERVER a365_s0 FOREIGN DATA WRAPPER a365_dummy;
CREATE FOREIGN TABLE ft (c1 int NOT NULL) SERVER a365_s0;
ALTER FOREIGN TABLE ft ADD COLUMN c8 int DEFAULT 0;
SELECT attname, atthasmissing, attmissingval FROM pg_attribute WHERE attrelid = 'ft'::regclass AND attnum > 0 ORDER BY attnum;
ALTER FOREIGN TABLE ft ALTER COLUMN c8 TYPE char(10);
SELECT attname, atthasmissing, attmissingval FROM pg_attribute WHERE attrelid = 'ft'::regclass AND attnum > 0 ORDER BY attnum;
SET client_min_messages = warning;
DROP FOREIGN DATA WRAPPER a365_dummy CASCADE;
DROP SCHEMA a365_ati CASCADE;
