-- domains over domains and arrays of them, as the catalogs show them
CREATE DOMAIN dm1 AS varchar(5);
CREATE DOMAIN dm2 AS dm1[];
CREATE DOMAIN dm3 AS dm1 CHECK (VALUE > '0');
CREATE DOMAIN dm4 AS numeric(6,2);
CREATE DOMAIN dm5 AS dm4[] DEFAULT NULL;
CREATE DOMAIN dm6 AS int DEFAULT NULL;
-- a default that doesn't fit fails when it is used
CREATE DOMAIN dm7 AS varchar(5) DEFAULT 'abcdefg';
CREATE DOMAIN dm8 AS dm4 DEFAULT 99999;
CREATE DOMAIN dm9 AS int DEFAULT 5;
CREATE DOMAIN dma AS dm9 DEFAULT NULL;
ALTER DOMAIN dm4 SET DEFAULT 123456;
CREATE DOMAIN dmb AS int DEFAULT 'x';
SELECT typname, format_type(typbasetype, typtypmod), typtypmod, typdefault, typdefaultbin IS NULL AS none, typndims FROM pg_type WHERE typname LIKE 'dm_' ORDER BY 1;
CREATE TABLE dmt (a int, b dm7, c dm8, d dm9, e dma, f dm6);
INSERT INTO dmt (a) VALUES (1);
INSERT INTO dmt (a, b) VALUES (1, 'x');
INSERT INTO dmt (a, b, c) VALUES (1, 'x', 2) RETURNING *;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'dmt'::regclass AND attnum > 0 ORDER BY attnum;
ALTER DOMAIN dm3 RENAME CONSTRAINT nope TO dm3_check;
ALTER DOMAIN dm3 RENAME CONSTRAINT dm3_check TO dm3_check;
-- VALUE is of the domain below
CREATE DOMAIN dmc AS dm3 CHECK (VALUE > 1);
CREATE DOMAIN dmc AS dm3 CHECK (VALUE::text <> 'x' AND length(VALUE) < 4 AND VALUE IS DISTINCT FROM 'y');
CREATE DOMAIN dmd AS dm2 CHECK (VALUE[1] <> 'x' AND VALUE[3] IS NULL);
SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE contypid IN ('dm3'::regtype, 'dmc'::regtype, 'dmd'::regtype) ORDER BY 1;
SELECT 'ab'::dmc, '{a}'::dmd;
SELECT 'x'::dmc;
SELECT '{a,b,c}'::dmd;
SELECT 'y'::dmc;
DROP DOMAIN dmc, dmd;
-- a range type goes to another schema without its multirange type
CREATE SCHEMA dms;
CREATE TYPE dmr AS RANGE (SUBTYPE = int, MULTIRANGE_TYPE_NAME = dmmr);
ALTER TYPE dmr SET SCHEMA dms;
SELECT typname, typnamespace::regnamespace FROM pg_type WHERE typname IN ('dmr', '_dmr', 'dmmr', '_dmmr') ORDER BY 1;
SELECT '{[1,3)}'::dmmr, multirange('[1,3)'::dms.dmr);
DROP SCHEMA dms CASCADE;
DROP TABLE dmt;
DROP DOMAIN dm1, dm2, dm3, dm4, dm5, dm6, dm7, dm8, dm9, dma;
-- a composite type isn't a member of itself, by whatever way
CREATE TYPE dmc AS (p int);
CREATE DOMAIN dmd AS dmc;
CREATE TYPE dme AS (q dmc);
CREATE TYPE dmr AS RANGE (SUBTYPE = dmc);
ALTER TYPE dmc ALTER ATTRIBUTE p TYPE dmc;
ALTER TYPE dmc ALTER ATTRIBUTE p TYPE dmd[];
ALTER TYPE dmc ALTER ATTRIBUTE p TYPE dme;
ALTER TYPE dmc ALTER ATTRIBUTE p TYPE dmr;
ALTER TYPE dmc ADD ATTRIBUTE z dmr;
ALTER TYPE dmc ADD ATTRIBUTE z dme;
DROP TYPE dmc CASCADE;
-- a domain's value from a subquery is read as its base type, which shows
CREATE DOMAIN dmx AS int DEFAULT NULL;
CREATE DOMAIN dmy AS dmx CHECK (VALUE > 0);
SELECT typname, typdefault, typdefaultbin IS NULL AS none FROM pg_type WHERE typname IN ('dmx', 'dmy') ORDER BY 1;
CREATE TABLE dmt (a dmx, b dmy);
CREATE VIEW dmv AS SELECT a, b + 1 AS c FROM (SELECT a, b FROM dmt UNION SELECT a, b FROM dmt) x WHERE a > 1 AND b IS NOT NULL;
CREATE VIEW dmw AS SELECT v.a > 1 AS b FROM (SELECT DISTINCT a FROM dmt) v JOIN dmt USING (a);
SELECT viewname, definition FROM pg_views WHERE viewname IN ('dmv', 'dmw') ORDER BY 1;
INSERT INTO dmt VALUES (2, 3), (NULL, 1);
SELECT * FROM dmv;
SELECT * FROM dmw;
DROP TABLE dmt CASCADE;
DROP DOMAIN dmx, dmy;
-- an identity isn't added where a partition's column has a default of its own
CREATE TABLE dmp (a int, b int NOT NULL) PARTITION BY RANGE (a);
CREATE TABLE dmp1 PARTITION OF dmp (b DEFAULT 4) FOR VALUES FROM (0) TO (9);
ALTER TABLE dmp ALTER b ADD GENERATED ALWAYS AS IDENTITY;
ALTER TABLE dmp1 ALTER b DROP DEFAULT;
ALTER TABLE dmp ALTER b ADD GENERATED ALWAYS AS IDENTITY;
INSERT INTO dmp (a) VALUES (1), (2) RETURNING tableoid::regclass, *;
DROP TABLE dmp;
