-- A composite type's dropped attribute stays in pg_attribute, as a dropped column of a table does (agent 363):
-- `........pg.dropped.N........`, attisdropped, no type, the length and alignment it had; the attributes after it
-- keep their numbers (pg_attribute, pg_depend's objsubid, comments, object descriptions, information_schema), and
-- an attribute added later takes the next number, never a dropped one's. roll kept the live attributes only and
-- numbered them by position, so each drop renumbered the rest and moved their comments. Values are as before:
-- a row of the type holds its live attributes, read and written without the dropped ones.
CREATE DOMAIN a363c_d AS int;
CREATE TYPE a363c_en AS ENUM ('a', 'b');
CREATE TYPE a363c_in AS (x int);
CREATE TYPE a363c_ct AS (e a363c_en, i a363c_in, t text COLLATE "C", ea a363c_en[], d a363c_d, n numeric(10,2));
COMMENT ON COLUMN a363c_ct.e IS 'the e';
COMMENT ON COLUMN a363c_ct.i IS 'the i';
COMMENT ON COLUMN a363c_ct.t IS 'the t';
COMMENT ON COLUMN a363c_ct.n IS 'the n';
SELECT attnum, attname, atttypid::regtype, attisdropped, attlen, attalign, attbyval, atttypmod, attndims, attcollation::regcollation, col_description(attrelid, attnum) FROM pg_attribute WHERE attrelid = 'a363c_ct'::regclass AND attnum > 0 ORDER BY attnum;
SELECT relnatts FROM pg_class WHERE relname = 'a363c_ct';
ALTER TYPE a363c_ct DROP ATTRIBUTE e;
SELECT attnum, attname, atttypid::regtype, attisdropped, attlen, attalign, attbyval, atttypmod, attndims, attcollation::regcollation, col_description(attrelid, attnum) FROM pg_attribute WHERE attrelid = 'a363c_ct'::regclass AND attnum > 0 ORDER BY attnum;
SELECT relnatts FROM pg_class WHERE relname = 'a363c_ct';
SELECT objsubid, refclassid::regclass, CASE WHEN refclassid = 'pg_type'::regclass THEN refobjid::regtype::text ELSE refobjid::regcollation::text END AS ref, deptype FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'a363c_ct'::regclass ORDER BY 1, 2, 3;
SELECT n, pg_describe_object('pg_class'::regclass, 'a363c_ct'::regclass, n) FROM generate_series(0, 7) n;
SELECT n, (pg_identify_object('pg_class'::regclass, 'a363c_ct'::regclass, n)).* FROM generate_series(1, 3) n;
SELECT ordinal_position, attribute_name, data_type, attribute_udt_name FROM information_schema.attributes WHERE udt_name = 'a363c_ct' ORDER BY 1;
-- An attribute added after a drop takes the next number; several commands in one statement; a rename and a new
-- type keep the number.
ALTER TYPE a363c_ct ADD ATTRIBUTE z int;
ALTER TYPE a363c_ct DROP ATTRIBUTE t, DROP ATTRIBUTE n, ADD ATTRIBUTE y text;
ALTER TYPE a363c_ct RENAME ATTRIBUTE i TO j;
ALTER TYPE a363c_ct ALTER ATTRIBUTE z TYPE bigint;
COMMENT ON COLUMN a363c_ct.y IS 'the y';
SELECT attnum, attname, atttypid::regtype, attisdropped, attlen, attalign, attbyval, atttypmod, attndims, attcollation::regcollation, col_description(attrelid, attnum) FROM pg_attribute WHERE attrelid = 'a363c_ct'::regclass AND attnum > 0 ORDER BY attnum;
SELECT relnatts FROM pg_class WHERE relname = 'a363c_ct';
SELECT objsubid, refclassid::regclass, CASE WHEN refclassid = 'pg_type'::regclass THEN refobjid::regtype::text ELSE refobjid::regcollation::text END AS ref, deptype FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'a363c_ct'::regclass ORDER BY 1, 2, 3;
SELECT ordinal_position, attribute_name, data_type, attribute_udt_name FROM information_schema.attributes WHERE udt_name = 'a363c_ct' ORDER BY 1;
SELECT objsubid, description FROM pg_description WHERE objoid = 'a363c_ct'::regclass ORDER BY 1;
-- Values: the live attributes, in their order.
SELECT ROW(ROW(1), '{a}', 2, 5, 'yy')::a363c_ct;
SELECT '("(1)","{a,b}",2,5,yy)'::a363c_ct;
SELECT (ROW(ROW(1), '{a}', 2, 5, 'yy')::a363c_ct).z, row_to_json(ROW(ROW(1), '{a}', 2, 5, 'yy')::a363c_ct);
CREATE TABLE a363c_t (id int, c a363c_ct);
INSERT INTO a363c_t VALUES (1, ROW(ROW(1), '{a}', 2, 5, 'yy')), (2, '("(7)",,3,,)');
SELECT id, c, (c).j, (c).ea, (c).d, (c).z, (c).y FROM a363c_t ORDER BY id;
-- A type an attribute is of, dropped with CASCADE: the attribute goes the same way.
DROP TYPE a363c_en CASCADE;
SELECT attnum, attname, atttypid::regtype, attisdropped, attlen, attalign, attbyval, atttypmod, attndims, attcollation::regcollation, col_description(attrelid, attnum) FROM pg_attribute WHERE attrelid = 'a363c_ct'::regclass AND attnum > 0 ORDER BY attnum;
SELECT objsubid, refclassid::regclass, CASE WHEN refclassid = 'pg_type'::regclass THEN refobjid::regtype::text ELSE refobjid::regcollation::text END AS ref, deptype FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'a363c_ct'::regclass ORDER BY 1, 2, 3;
SELECT id, c FROM a363c_t ORDER BY id;
-- A table of the type has its own columns, dropped ones kept the same way.
CREATE TYPE a363c_ty AS (a int, b text, c int);
CREATE TABLE a363c_of OF a363c_ty;
ALTER TYPE a363c_ty DROP ATTRIBUTE b CASCADE;
ALTER TYPE a363c_ty ADD ATTRIBUTE d int CASCADE;
SELECT attrelid::regclass, attnum, attname, atttypid::regtype, attisdropped FROM pg_attribute WHERE attrelid IN ('a363c_ty'::regclass, 'a363c_of'::regclass) AND attnum > 0 ORDER BY 1, 2;
DROP TABLE a363c_of;
DROP TABLE a363c_t;
-- ALTER TYPE ... DROP ATTRIBUTE CASCADE that reaches an attribute of another type (of a view's row type, the view
-- reading the dropped attribute; agent 361's review): that type's stored rows lose the field too.
CREATE TYPE a363c_t1 AS (a int, b int);
CREATE TABLE a363c_h (c a363c_t1);
INSERT INTO a363c_h VALUES (ROW(7, 8));
CREATE VIEW a363c_v AS SELECT (c).a AS a FROM a363c_h;
CREATE TYPE a363c_t3 AS (f int, g a363c_v, k int);
CREATE TABLE a363c_u (r a363c_t3);
INSERT INTO a363c_u VALUES (ROW(1, ROW(2), 4));
ALTER TYPE a363c_t1 DROP ATTRIBUTE a;
ALTER TYPE a363c_t1 DROP ATTRIBUTE a CASCADE;
SELECT r, (r).k FROM a363c_u;
SELECT c FROM a363c_h;
SELECT attrelid::regclass, attnum, attname, atttypid::regtype, attisdropped FROM pg_attribute WHERE attrelid IN ('a363c_t1'::regclass, 'a363c_t3'::regclass) AND attnum > 0 ORDER BY 1, 2;
DROP TABLE a363c_u, a363c_h;
DROP TYPE a363c_t3, a363c_t1;
DROP TYPE a363c_ty, a363c_ct, a363c_in;
DROP DOMAIN a363c_d;
