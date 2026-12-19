-- A composite type's field of a domain type (or of an array of one) depends on the domain (agent 361): DROP DOMAIN
-- is refused while there is one. roll recorded the field's dependency on its base type only: the domain was dropped
-- and the composite type kept a field of a type that no longer existed.
CREATE DOMAIN a361k_d AS int CHECK (VALUE > 0);
CREATE DOMAIN a361k_e AS text;
CREATE TYPE a361k_ct AS (f a361k_d, g varchar(5), h a361k_d[], e a361k_e);
DROP DOMAIN a361k_d;
DROP DOMAIN a361k_e;
SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 'a361k_ct'::regclass ORDER BY attnum;
SELECT objid::regclass, objsubid, refobjid::regtype, deptype FROM pg_depend WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_type'::regclass AND objid = 'a361k_ct'::regclass ORDER BY 2, 3;
CREATE TYPE a361k_ct2 AS (a int);
ALTER TYPE a361k_ct2 ADD ATTRIBUTE b a361k_e;
DROP DOMAIN a361k_e;
ALTER TYPE a361k_ct2 ALTER ATTRIBUTE a TYPE a361k_d;
DROP DOMAIN a361k_d;
ALTER TYPE a361k_ct2 RENAME ATTRIBUTE b TO b2;
DROP DOMAIN a361k_e;
SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 'a361k_ct2'::regclass ORDER BY attnum;
ALTER TYPE a361k_ct2 DROP ATTRIBUTE b2;
ALTER TYPE a361k_ct DROP ATTRIBUTE e;
DROP DOMAIN a361k_e;
SELECT attrelid::regclass, attname, atttypid::regtype FROM pg_attribute WHERE attrelid IN ('a361k_ct'::regclass, 'a361k_ct2'::regclass) AND NOT attisdropped AND attnum > 0 ORDER BY 1, attnum;
DROP TYPE a361k_ct2;
DROP DOMAIN a361k_d CASCADE;
SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 'a361k_ct'::regclass AND NOT attisdropped ORDER BY attnum;
DROP TYPE a361k_ct;
