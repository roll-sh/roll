-- What compares two strings whose collations conflict fails when it comes to it, and only then: built-ins, functions in FROM, sub-selects, aggregates.
CREATE DATABASE locale_rai TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_rai
CREATE TABLE t(k int, c text COLLATE "C", u text COLLATE "en-US-x-icu", ac text[] COLLATE "C", au text[] COLLATE "en-US-x-icu");
INSERT INTO t VALUES (1, 'a', 'A', '{a,b}', '{A,b}'), (2, NULL, 'A', '{a}', '{A}'), (3, 'a', NULL, NULL, '{A}'), (4, '', '', '{}', '{}'), (5, 'aXb', 'X', '{NULL,a}', '{a,NULL}'), (6, 'b', '', '{{a,b},{c,d}}', '{b}'), (7, 'x', 'xy', '{NULL,NULL}', '{NULL}');
CREATE FUNCTION f(text, text) RETURNS boolean LANGUAGE internal IMMUTABLE STRICT AS 'text_lt';
CREATE FUNCTION sd(text, text) RETURNS boolean LANGUAGE internal IMMUTABLE STRICT SECURITY DEFINER AS 'text_lt';
CREATE FUNCTION said(q text) RETURNS text LANGUAGE plpgsql AS $$DECLARE r text; BEGIN EXECUTE q INTO r; RETURN coalesce(r, 'NULL'); EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || ' ' || SQLERRM; END$$;
SELECT e, k, said(format('SELECT (%s)::text FROM t WHERE k = %s', e, k)) FROM (VALUES
  (0, $$array_position(ac, u)$$),
  (1, $$array_position(ac, u, 2)$$),
  (2, $$array_positions(ac, u)::text$$),
  (3, $$array_remove(ac, u)::text$$),
  (4, $$array_replace(ac, u, 'q')::text$$),
  (5, $$array_replace(ac, 'a', u)::text$$),
  (6, $$array_sort(ac || u)::text$$),
  (7, $$array_sort(ac || au)::text$$),
  (8, $$array_sort(ARRAY[c || u])::text$$),
  (9, $$string_to_array(c, u)::text$$),
  (10, $$string_to_array(c, NULL, u)::text$$),
  (11, $$string_to_array(c, '', u)::text$$),
  (12, $$string_to_array(c, 'X', u)::text$$),
  (13, $$arraycontains(ac, au)$$),
  (14, $$arraycontained(ac, au)$$),
  (15, $$arrayoverlap(ac, au)$$),
  (16, $$hashtext(c || u) IS NULL$$),
  (17, $$hashtextextended(c || u, 1) IS NULL$$),
  (18, $$hashbpchar((c || u)::bpchar) IS NULL$$),
  (19, $$hash_array(ac || au) IS NULL$$),
  (20, $$hash_array_extended(ac || au, 1) IS NULL$$),
  (21, $$width_bucket(c, au)$$),
  (22, $$width_bucket(u, ac)$$),
  (23, $$text_larger(c, u)$$),
  (24, $$array_larger(ac, au)::text$$),
  (25, $$btarraycmp(ac, au)$$),
  (26, $$array_eq(ac, au)$$),
  (27, $$greatest(c, u)$$),
  (28, $$nullif(c, u)$$),
  (29, $$starts_with(c, u)$$),
  (30, $$strpos(c, u)$$),
  (31, $$replace(c, u, 'z')$$),
  (32, $$split_part(c, u, 1)$$),
  (33, $$translate(c, u, 'z')$$),
  (34, $$btrim(c, u)$$),
  (35, $$overlay(c placing u from 1)$$),
  (36, $$concat(c, u)$$),
  (37, $$format('%s%s', c, u)$$),
  (38, $$regexp_count(c, u)$$),
  (39, $$regexp_split_to_array(c, u)::text$$),
  (40, $$c SIMILAR TO u$$),
  (41, $$substring(c from u)$$),
  (42, $$to_tsvector('simple', c || u)::text$$),
  (43, $$c ^@ u$$),
  (44, $$ROW(c) = ROW(u)$$),
  (45, $$ROW(c,1) < ROW(u,2)$$),
  (46, $$c = ANY (au)$$),
  (47, $$u <> ALL (ac)$$),
  (48, $$lower(c || u)$$),
  (49, $$casefold(c || u)$$),
  (50, $$(SELECT count(*) FROM string_to_table(c, u))$$),
  (51, $$(SELECT count(*) FROM unnest(ac || au) z(x) WHERE x = 'a')$$),
  (52, $$(SELECT min(x) FROM unnest(ARRAY[c, u]) z(x))$$),
  (53, $$(SELECT mode() WITHIN GROUP (ORDER BY x) FROM unnest(ARRAY[c, u]) z(x))$$),
  (54, $$to_jsonb(c || u)::text$$),
  (55, $$EXISTS (SELECT 1 FROM t z WHERE z.c = t.u)$$),
  (56, $$NOT EXISTS (SELECT 1 FROM t z WHERE z.c = t.u)$$),
  (57, $$c = ANY (ARRAY(SELECT u FROM t))$$),
  (58, $$(SELECT array_agg(z.c ORDER BY z.c) FROM t z)::text$$)
) v(i, e), generate_series(1, 7) k ORDER BY i, k;
SELECT min(x) FROM t, unnest(ARRAY[c, u]) z(x);
SELECT string_agg(x, '' ORDER BY x) FROM t, unnest(ARRAY[c, u]) z(x);
SELECT string_agg(x, '' ORDER BY x) FROM t, unnest(ARRAY[c, u]) z(x) WHERE k = 99;
SELECT mode() WITHIN GROUP (ORDER BY x) FROM t, unnest(ARRAY[c, u]) z(x) WHERE k = 99;
SELECT x FROM t, unnest(ARRAY[c, u]) z(x) ORDER BY x;
-- (A domain's value and a cast one have their type's default again. hashname needs no collation. A function's columns that are merged have the body's.)
CREATE DOMAIN dc AS text COLLATE "C";
CREATE FUNCTION rd(text) RETURNS dc LANGUAGE sql IMMUTABLE AS 'SELECT $1::dc';
CREATE FUNCTION rx(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END';
CREATE FUNCTION rv(text) RETURNS varchar LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END';
CREATE FUNCTION rt(text, int) RETURNS TABLE(x text, y int) LANGUAGE sql IMMUTABLE AS 'SELECT $1, $2';
SELECT min(z.x) FROM t, rd(coalesce(c, u)) z(x);
SELECT min(z.x) FROM t, rv(coalesce(c, u)) z(x);
SELECT min(z.x) FROM t, rx(coalesce(c, u)) z(x);
SELECT min(z.x::varchar), min(z.x::varchar::text), count(*) FILTER (WHERE z.x::varchar(3) < 'b') FROM t, rx(coalesce(c, u)) z(x);
SELECT min(x::varchar) FROM (SELECT coalesce(c, u) x FROM t) z;
SELECT hash_array(ARRAY[c::name, u::name]) = hash_array(ARRAY[c, u::name]::name[]) h, hash_array_extended(ARRAY[c::name, u::name], 1) IS NULL x FROM t WHERE k = 1;
SELECT array_sort(ARRAY[c::name, u::name]) FROM t WHERE k = 1;
SELECT string_agg(x, ',') FROM (SELECT z.x FROM t, rt(u, k) z ORDER BY z.x) y;
SELECT string_agg(x, ',') FROM (SELECT z.x FROM t, rt(c, k) z WHERE z.x > 'A' ORDER BY z.x) y;
SELECT string_agg(y, '' ORDER BY y) FROM t, unnest(ARRAY[k], ARRAY[c || u]) z(x, y);
SELECT string_agg(y, ' ' ORDER BY y) FROM unnest(ARRAY[1, 2, 3], ARRAY['b', 'B', 'a'] COLLATE "C") z(x, y);
-- (18.6 hashes here, and says so: the engine compares.)
SELECT left(said('SELECT count(*) FROM t WHERE k = 9 OR EXISTS (SELECT 1 FROM t z WHERE z.c = t.u)'), 5);
SELECT count(*) FROM t WHERE c = ANY (ARRAY(SELECT u FROM t));
SELECT 'B' = ANY (ARRAY(SELECT 'b' COLLATE "C")) x, 'B' < ANY (ARRAY(SELECT 'a' COLLATE "C")) y;
WITH RECURSIVE r(x) AS (SELECT CASE WHEN k = 1 THEN c ELSE u END FROM t UNION SELECT x FROM r WHERE false) SELECT count(*) FROM r;
WITH RECURSIVE r(x) AS (SELECT CASE WHEN k = 1 THEN c ELSE u END FROM t UNION ALL SELECT x FROM r WHERE false) SELECT count(*) FROM r;
WITH RECURSIVE r(x) AS (SELECT c FROM t UNION SELECT u FROM t, r WHERE false) SELECT count(*) FROM r;
SELECT z.* FROM t, f(c, u) z WHERE k = 1;
SELECT z.* FROM t, f(c, u) z WHERE k = 2;
SELECT sd(c, u) FROM t WHERE k = 1;
SELECT z.* FROM t, ROWS FROM (f(c, u), f('a', 'b')) z WHERE k = 1;
EXPLAIN (COSTS OFF) SELECT x FROM t, unnest(ARRAY[c, u]) z(x) ORDER BY x;
