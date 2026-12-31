-- Inside a function a parameter is of the domain it is declared as, or that its argument has where it is polymorphic, as in 18.6.
CREATE DOMAIN a102_d AS int CHECK (value > 0);
CREATE DOMAIN a102_e AS int;
CREATE FUNCTION a102_o(a102_d) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT 'domain'$$;
CREATE FUNCTION a102_o(int) RETURNS text LANGUAGE sql IMMUTABLE AS $$SELECT 'int'$$;
CREATE FUNCTION a102_any(anyelement) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT a102_o($1)';
CREATE FUNCTION a102_type(anyelement) RETURNS text LANGUAGE sql STABLE AS 'SELECT pg_typeof($1)::text';
CREATE FUNCTION a102_dom(a a102_d) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT a102_o(a)';
CREATE FUNCTION a102_int(int) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT a102_o($1)';
CREATE FUNCTION a102_atom(a a102_d) RETURNS text LANGUAGE sql IMMUTABLE BEGIN ATOMIC SELECT a102_o(a); END;
CREATE FUNCTION a102_vol(anyelement) RETURNS text LANGUAGE sql VOLATILE AS 'SELECT a102_o($1) || (SELECT a102_o($1)) FROM generate_series(1, 1)';
CREATE FUNCTION a102_arr(anyarray) RETURNS text LANGUAGE sql STABLE AS 'SELECT pg_typeof($1)::text || pg_typeof($1[1])::text';
-- The domain's column first, and second.
CREATE TABLE a102_a(d a102_d, k int, e a102_e);
CREATE TABLE a102_b(k int, d a102_d, e a102_e);
INSERT INTO a102_a VALUES (1, 2, 3);
INSERT INTO a102_b VALUES (2, 1, 3);
SELECT a102_any(d), a102_type(d), a102_dom(d), a102_int(d), a102_atom(d), a102_vol(d), a102_arr(ARRAY[d]) FROM a102_a;
SELECT a102_any(d), a102_type(d), a102_dom(d), a102_int(d), a102_atom(d), a102_vol(d), a102_arr(ARRAY[d]) FROM a102_b;
SELECT a102_any(k), a102_type(k), a102_dom(k), a102_int(k), a102_atom(k), a102_vol(k), a102_arr(ARRAY[k]) FROM a102_a;
SELECT a102_any(e), a102_type(e), a102_dom(e), a102_int(e), a102_atom(e), a102_vol(e), a102_o(e) FROM a102_a;
SELECT a102_any(1::a102_d), a102_type(1::a102_d), a102_dom(1), a102_int(1::a102_d), a102_atom(1), a102_vol(1::a102_d), a102_any(1), a102_type(1);
CREATE FUNCTION a102_co(a102_d) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT pg_typeof(coalesce($1, NULL))::text || pg_typeof(coalesce($1, $1))::text';
CREATE FUNCTION a102_ca(a102_d[]) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT pg_typeof(coalesce($1, NULL))::text';
SELECT a102_co(1), a102_co(d), pg_typeof(coalesce(d, NULL)), a102_ca('{1}'), a102_ca(ARRAY[d]), pg_typeof(coalesce(ARRAY[d], NULL)) FROM a102_a;
PREPARE a102_p(a102_d, int) AS SELECT a102_any($1), a102_any($2), a102_vol($1), a102_vol($2);
EXECUTE a102_p(1, 1);
-- A CHECK takes the row.
CREATE TABLE a102_c(d a102_d CHECK (a102_any(d) = 'domain' AND a102_type(d) = 'a102_d'), k int CHECK (a102_any(k) = 'int'));
INSERT INTO a102_c VALUES (1, 1);
-- Policies show and hide what they should.
CREATE ROLE a102_r;
CREATE TABLE a102_p1(d a102_d);
CREATE TABLE a102_p2(d a102_d);
INSERT INTO a102_p1 VALUES (1);
INSERT INTO a102_p2 VALUES (1);
CREATE POLICY p ON a102_p1 USING (a102_any(d) = 'domain');
CREATE POLICY p ON a102_p2 USING (a102_type(d) <> 'a102_d' OR a102_any(d) = 'int');
ALTER TABLE a102_p1 ENABLE ROW LEVEL SECURITY;
ALTER TABLE a102_p2 ENABLE ROW LEVEL SECURITY;
GRANT SELECT ON a102_p1, a102_p2 TO a102_r;
SET ROLE a102_r;
SELECT count(*) AS shown FROM a102_p1;
SELECT count(*) AS hidden FROM a102_p2;
RESET ROLE;
DROP TABLE a102_p1, a102_p2;
DROP ROLE a102_r;
-- A trigger's WHEN, a rule's condition, a stored column, a view.
CREATE FUNCTION a102_t() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN new.k := 7; RETURN new; END';
CREATE TABLE a102_w(d a102_d, k int, g text GENERATED ALWAYS AS (a102_any(d) || a102_any(k)) STORED);
CREATE TRIGGER t BEFORE INSERT ON a102_w FOR EACH ROW WHEN (a102_any(new.d) = 'domain' AND a102_any(new.k) = 'int') EXECUTE FUNCTION a102_t();
CREATE RULE r AS ON DELETE TO a102_w WHERE a102_any(old.d) = 'domain' DO INSTEAD NOTHING;
CREATE VIEW a102_v AS SELECT a102_any(d) AS a, a102_type(d) AS t, a102_any(k) AS k FROM a102_w;
INSERT INTO a102_w VALUES (1, 1);
DELETE FROM a102_w;
SELECT * FROM a102_w;
SELECT * FROM a102_v;
-- A PL/pgSQL variable of a domain over a composite type starts out as NULL, whatever its fields' domains ask.
CREATE DOMAIN a102_n AS int NOT NULL;
CREATE TYPE a102_ct AS (h a102_n, g text);
CREATE DOMAIN a102_oc AS a102_ct CHECK (value IS NULL OR (value).g <> 'q');
CREATE DOMAIN a102_on AS a102_ct NOT NULL;
DO $$DECLARE v a102_oc; BEGIN RAISE NOTICE 'starts as NULL: %', v IS NULL; v := ROW(1, 'x'); v.g := 'y'; RAISE NOTICE 'then %', v; END$$;
DO $$DECLARE v a102_on; BEGIN RAISE NOTICE 'not reached'; END$$;
DO $$DECLARE v a102_oc := ROW(NULL, 'x'); BEGIN RAISE NOTICE 'not reached'; END$$;
