-- The type of a COLLATE over a domain is the domain, with its CHECK, and a function's result is of the type it declares: in a table made of a query too.
CREATE DATABASE locale_dt LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0;
\c locale_dt
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE DOMAIN dc AS text COLLATE "C";
CREATE DOMAIN dch AS text COLLATE "C" CHECK (value <> 'qq');
CREATE DOMAIN dn AS int CHECK (value > 0);
CREATE FUNCTION a1(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT $1 COLLATE public.ci$$;
CREATE FUNCTION a2(dc) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT $1$$;
CREATE FUNCTION a3(text) RETURNS dch LANGUAGE sql IMMUTABLE AS $$SELECT $1$$;
CREATE FUNCTION a4(text) RETURNS dch LANGUAGE sql IMMUTABLE AS $$SELECT $1 COLLATE public.ci$$;
CREATE FUNCTION a5(dn) RETURNS int LANGUAGE sql IMMUTABLE AS $$SELECT $1$$;
CREATE TABLE t(id int, d text, k dc, z text COLLATE ci, n dn);
INSERT INTO t VALUES (1, 'a', 'a', 'a', 1), (2, 'B', 'B', 'B', 2);
SELECT pg_typeof(k COLLATE "C"), pg_typeof(k COLLATE ci), pg_typeof(d::dch COLLATE ci), pg_typeof((SELECT k COLLATE ci)), pg_typeof(k::text COLLATE ci), pg_typeof(ARRAY[k COLLATE ci]) FROM t WHERE id = 1;
SELECT pg_typeof(a1(k)), pg_typeof(a2(d)), pg_typeof(a2(k)), pg_typeof(a3(d COLLATE "C")), pg_typeof(a4(z)), pg_typeof(a5(id)), pg_typeof(a5(n)), pg_typeof(ARRAY[a2(k)]) FROM t WHERE id = 1;
CREATE TABLE n1 AS SELECT k k0, k COLLATE "C" k1, k COLLATE ci k2, d::dch COLLATE ci d1, d::dch d2, (SELECT k) s, k || '' e FROM t;
CREATE TABLE n2 AS SELECT a1(k) a1k, a1(d) a1d, a2(d) a2d, a3(d) a3d, a3(d COLLATE "C") a3c, a3(z) a3z, a4(d) a4d, a4(d COLLATE "C") a4c, a5(id) a5i, a1(a3(d)) aa FROM t;
CREATE VIEW v2 AS SELECT a1(k) a1k, a1(d) a1d, a2(d) a2d, a3(d) a3d, a3(d COLLATE "C") a3c, a3(z) a3z, a4(d) a4d, a4(d COLLATE "C") a4c, a5(id) a5i, a1(a3(d)) aa FROM t;
CREATE MATERIALIZED VIEW m2 AS SELECT * FROM v2;
SELECT d::dch COLLATE ci x, a3(d) y INTO n3 FROM t;
SELECT attrelid::regclass::text, attname, format_type(atttypid, atttypmod), collname FROM pg_attribute LEFT JOIN pg_collation c ON c.oid = attcollation WHERE attrelid::regclass::text IN ('n1', 'n2', 'v2', 'm2', 'n3') AND attnum > 0 ORDER BY attrelid::regclass::text COLLATE "C", attnum;
INSERT INTO n1(d1) VALUES ('qq');
INSERT INTO n2(a3c) VALUES ('qq');
INSERT INTO n2(a3d) VALUES ('qq');
INSERT INTO n2(a2d, a5i) VALUES ('qq', -1);
-- They sort and compare by what the catalog says.
SELECT string_agg(a3d, ' ' ORDER BY a3d), string_agg(a3c, ' ' ORDER BY a3c), string_agg(a4d, ' ' ORDER BY a4d), count(*) FILTER (WHERE a3z = 'A'), count(*) FILTER (WHERE a3d < 'B'), count(*) FILTER (WHERE a3c < 'B') FROM n2;
CREATE INDEX ON n2(a3d);
CREATE INDEX ON t(a2(d));
SET enable_seqscan = off;
SELECT count(*) FROM n2 WHERE a3d < 'B';
SELECT a3d FROM n2 ORDER BY a3d;
SELECT count(*) FROM t WHERE a2(d) < 'B';
SELECT id FROM t WHERE a2(d) = 'B';
CREATE TABLE n4(x dc COLLATE "default", y dc);
SELECT attname, collname FROM pg_attribute JOIN pg_collation c ON c.oid = attcollation WHERE attrelid = 'n4'::regclass ORDER BY attnum;
