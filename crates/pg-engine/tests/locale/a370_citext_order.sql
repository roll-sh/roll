-- citext's ordering operators, functions and aggregates follow the collation, the database's default one too
CREATE DATABASE locale_cto LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0;
\c locale_cto
CREATE EXTENSION citext; CREATE TABLE t (k citext, c citext COLLATE "C", n int); INSERT INTO t SELECT v, v, i FROM unnest('{ä,b,A,Z,_x,a-b,ab,Ä}'::text[]) WITH ORDINALITY x(v, i);
SELECT 'ä'::citext < 'b', 'ä'::citext > 'b', 'ä'::citext <= 'b', 'ä'::citext >= 'b', citext_lt('ä', 'b'), citext_cmp('ä', 'b'), citext_larger('ä', 'b'), citext_smaller('ä', 'b'), greatest('ä'::citext, 'b'), least('ä'::citext, 'b'), 'ä'::citext BETWEEN 'a' AND 'b', 'Ä'::citext = 'ä', 'ä'::citext ~<~ 'b';
SELECT 'ä'::citext < 'b' COLLATE "C", 'ä'::citext < 'b' COLLATE "de-x-icu", citext_cmp('ä' COLLATE "C", 'b') > 0; SELECT 'ä'::citext COLLATE "C" < 'b'::citext COLLATE "de-x-icu"; SELECT count(*) FROM t WHERE k < c; SELECT count(*) FROM t WHERE k = c;
SELECT max(k), min(k), max(c), min(c), max(k COLLATE "C") FROM t; SELECT string_agg(k::text, ' ' ORDER BY k, n), string_agg(k::text, ' ' ORDER BY k DESC, n), string_agg(c::text, ' ' ORDER BY c, n), string_agg(k::text, ' ' ORDER BY k COLLATE "C", n) FROM t;
SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k < 'b'; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < 'b'; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k > ANY ('{ab,z}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE (k, n) < ('ab', 3);
SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < ANY ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c >= ALL ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k < ANY ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE ARRAY[c] < ARRAY['b'::citext]; SELECT max(ARRAY[c]), min(ARRAY[c]), max(ARRAY[k]), min(ARRAY[k]) FROM t; SELECT string_agg(k::text, ' ' ORDER BY ARRAY[c], n), string_agg(k::text, ' ' ORDER BY ARRAY[k], n) FROM t;
CREATE INDEX ti ON t (k); CREATE INDEX tc ON t (c); SET enable_seqscan = off; SET enable_sort = off;
SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k < 'b'; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < 'b'; SELECT k FROM t WHERE k >= 'a-b' AND k < 'b' ORDER BY k; SELECT c FROM t WHERE c >= 'a-b' ORDER BY c, n; SELECT max(k), max(c) FROM t; EXPLAIN (COSTS OFF) SELECT k FROM t WHERE k < 'b' ORDER BY k; EXPLAIN (COSTS OFF) SELECT c FROM t WHERE c < 'b' ORDER BY c; EXPLAIN (COSTS OFF) SELECT c FROM t WHERE c < 'b' COLLATE "de-x-icu";
RESET enable_seqscan; RESET enable_sort; SET enable_hashjoin = off; SET enable_nestloop = off; SELECT count(*) FROM t a JOIN t b ON a.k = b.k; SELECT count(*) FROM t a JOIN t b ON a.c = b.c; RESET enable_hashjoin; RESET enable_nestloop;
SELECT k, rank() OVER (ORDER BY k), first_value(c) OVER (ORDER BY c) FROM t ORDER BY n; SELECT DISTINCT k FROM t WHERE k > 'b' ORDER BY k; SELECT percentile_disc(0.5) WITHIN GROUP (ORDER BY k) FROM t;
CREATE TABLE p (k citext, n int) PARTITION BY RANGE (k); CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (MINVALUE) TO ('b'); CREATE TABLE p2 PARTITION OF p FOR VALUES FROM ('b') TO (MAXVALUE); INSERT INTO p SELECT k, n FROM t;
SELECT tableoid::regclass, string_agg(k::text, ' ' ORDER BY n) FROM p GROUP BY 1 ORDER BY 1; SELECT string_agg(k::text, ' ' ORDER BY n) FROM p WHERE k < 'ab'; EXPLAIN (COSTS OFF) SELECT * FROM p WHERE k < 'ab'; SELECT string_agg(k::text, ' ' ORDER BY n) FROM p WHERE k < 'ab' COLLATE "C"; EXPLAIN (COSTS OFF) SELECT * FROM p WHERE k < 'ab' COLLATE "C";
CREATE TABLE ck (k citext CHECK (k < 'b'), g bool GENERATED ALWAYS AS (k < 'ab') STORED); INSERT INTO ck VALUES ('ä'); INSERT INTO ck VALUES ('Z'); TABLE ck; PREPARE q(citext) AS SELECT count(*) FROM t WHERE k < $1; EXECUTE q('b'); EXECUTE q('ab');
\c postgres
CREATE DATABASE locale_ctq LOCALE 'C' TEMPLATE template0;
\c locale_ctq
CREATE EXTENSION citext; CREATE TABLE t (k citext, c citext COLLATE "en-US-x-icu", n int); INSERT INTO t SELECT v, v, i FROM unnest('{ä,b,A,Z,_x,a-b,ab,Ä}'::text[]) WITH ORDINALITY x(v, i);
SELECT max(k), min(k), max(c), min(c) FROM t; SELECT string_agg(k::text, ' ' ORDER BY k, n), string_agg(c::text, ' ' ORDER BY c, n) FROM t; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k < 'b'; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < 'b'; SELECT greatest(c, 'b') FROM t ORDER BY n;
SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < ANY ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c >= ALL ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE k < ANY ('{b,A}'::citext[]); SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE ARRAY[c] < ARRAY['b'::citext]; SELECT max(ARRAY[c]), min(ARRAY[c]), max(ARRAY[k]), min(ARRAY[k]) FROM t; SELECT string_agg(k::text, ' ' ORDER BY ARRAY[c], n), string_agg(k::text, ' ' ORDER BY ARRAY[k], n) FROM t;
CREATE INDEX ti ON t (k); CREATE INDEX tc ON t (c); SET enable_seqscan = off; SELECT string_agg(k::text, ' ' ORDER BY n) FROM t WHERE c < 'b'; SELECT c FROM t WHERE c < 'b' ORDER BY c, n; SELECT k FROM t WHERE k < 'b' ORDER BY k; EXPLAIN (COSTS OFF) SELECT c FROM t WHERE c < 'b' ORDER BY c;
\c postgres
DROP DATABASE locale_cto;
DROP DATABASE locale_ctq;
-- a made aggregate's transition function runs under the aggregate's collation, whatever columns the table has
CREATE DATABASE locale_ctr LOCALE 'C' TEMPLATE template0;
\c locale_ctr
CREATE FUNCTION big(text, text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS 'SELECT CASE WHEN $1 > $2 THEN $1 ELSE $2 END'; CREATE FUNCTION bigp(text, text) RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT AS 'BEGIN IF $1 > $2 THEN RETURN $1; END IF; RETURN $2; END';
CREATE AGGREGATE m1(text) (SFUNC = big, STYPE = text); CREATE AGGREGATE m2(text) (SFUNC = bigp, STYPE = text); CREATE AGGREGATE m3(text) (SFUNC = text_larger, STYPE = text, COMBINEFUNC = text_larger); CREATE AGGREGATE m4(text ORDER BY text) (SFUNC = text_larger, STYPE = text);
CREATE TABLE t (a text COLLATE "en-US-x-icu", b text, c text COLLATE "C"); INSERT INTO t SELECT v, v, v FROM unnest('{a,B,c,D,_}'::text[]) v;
SELECT m1(a), m1(b), m1(c) FROM t; SELECT m2(a), m2(b), m2(c) FROM t; SELECT m3(a), m3(b), m3(c) FROM t; SELECT m1(b COLLATE "en-US-x-icu"), m2(b COLLATE "en-US-x-icu"), m3(a COLLATE "C"), max(a), max(b), max(b COLLATE "en-US-x-icu") FROM t;
SELECT m3(b) OVER (ORDER BY c ROWS 1 PRECEDING), m3(a) OVER (ORDER BY c ROWS 1 PRECEDING), c FROM t ORDER BY c; SELECT b < 'a', m3(b), m3(a) FROM t GROUP BY 1 ORDER BY 1; SELECT m3(DISTINCT a), m3(b ORDER BY a), m3(a) FILTER (WHERE b <> 'D') FROM t; SELECT m2(a || b), m2(b || c COLLATE "C") FROM t; SELECT m2(b || c) FROM t; SELECT (SELECT m3(x.b || y.a) FROM t y) FROM t x ORDER BY 1 LIMIT 2;
\c postgres
DROP DATABASE locale_ctr;
