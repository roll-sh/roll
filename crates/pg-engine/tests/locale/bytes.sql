-- In a database whose default collation is ICU's: what compares by bytes whatever the collation (the pattern operators and their
-- functions, bytea's, lexemes', anything under COLLATE "C"), what goes by the default (text, jsonb), and that an index and a sort
-- give one order.
CREATE DATABASE locale_bytes TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_bytes
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE k (id int, t text, c text COLLATE "C", e text COLLATE "en-x-icu", b bpchar(6), y bytea, v tsvector, j jsonb);
INSERT INTO k SELECT o, x, x, x, x, convert_to(x, 'UTF8'), to_tsvector('simple', x), to_jsonb(x) FROM unnest(ARRAY['é', E'e\u0301', 'e', 'E', 'a', 'B', 'A', 'b', '~', '-', '', 'a-b', 'ab', 'a b', 'ß', 'ss', 'z', 'Z', 'aa', 'BB', E'E\u0301', 'É', 'x', 'Y', '1', '_', E'a\u0301', 'á', 'w1', 'W1']) WITH ORDINALITY u(x, o);
ANALYZE k;
-- cmp functions.
SELECT x, y, bttextcmp(x, y), sign(bttextcmp(x COLLATE "C", y)), bttextcmp(x COLLATE "en-x-icu", y), sign(bttext_pattern_cmp(x, y)), sign(bpcharcmp(x::bpchar COLLATE "C", y::bpchar)), bpcharcmp(x::bpchar, y::bpchar), sign(btbpchar_pattern_cmp(x::bpchar, y::bpchar)), sign(byteacmp(convert_to(x, 'UTF8'), convert_to(y, 'UTF8'))), convert_to(x, 'UTF8') < convert_to(y, 'UTF8'), btnamecmp(x::name, y::name) > 0, sign(btnametextcmp(x::name, y)), sign(bttextnamecmp(x, y::name)), text_larger(x, y), text_smaller(x COLLATE "C", y), bpchar_larger(x::bpchar, y::bpchar), bytea_larger(convert_to(x, 'UTF8'), convert_to(y, 'UTF8')) FROM (VALUES ('é', E'e\u0301'), (E'e\u0301', 'é'), ('a', 'B'), ('~', 'a'), ('-', 'a'), ('E', 'e'), ('ab', 'a-b'), ('ss', 'ß'), ('a', 'a')) p(x, y);
-- sorts, without and with an index.
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY c) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY e) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY b, id) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY y) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY v, id) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY j) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t USING ~<~) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY e USING ~>~) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t COLLATE "C") q;
CREATE INDEX kt ON k (t);
CREATE INDEX kc ON k (c);
CREATE INDEX ke ON k (e);
CREATE INDEX kb ON k (b, id);
CREATE INDEX ky ON k (y);
CREATE INDEX kv ON k (v, id);
CREATE INDEX kj ON k (j);
CREATE INDEX kp ON k (t text_pattern_ops);
CREATE INDEX ktc ON k (t COLLATE "C");
CREATE INDEX kep ON k (e text_pattern_ops);
RESET enable_indexscan;
SET enable_seqscan = off;
SET enable_sort = off;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY c) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY e) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY b, id) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY y) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY v, id) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY j) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t USING ~<~) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY e USING ~>~) q;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM k ORDER BY t COLLATE "C") q;
RESET ALL;
-- min max, windows, distinct, merge joins.
SELECT min(t), max(t), min(c), max(c), min(e), max(e), min(b), max(b), min(t COLLATE "C"), max(t COLLATE "C"), min(y), max(y) FROM k;
SELECT string_agg(id || ':' || r, ',' ORDER BY id) FROM (SELECT id, rank() OVER (ORDER BY t) r FROM k) q;
SELECT string_agg(id || ':' || r, ',' ORDER BY id) FROM (SELECT id, dense_rank() OVER (ORDER BY t USING ~<~) r FROM k) q;
SELECT count(DISTINCT t), count(DISTINCT e), count(DISTINCT t COLLATE ci), count(DISTINCT b) FROM k;
SELECT string_agg(x, ',') FROM (SELECT DISTINCT ON (t COLLATE "C") t x FROM k ORDER BY t COLLATE "C") q;
SET enable_hashjoin = off;
SET enable_nestloop = off;
SELECT count(*), sum(p.id) FROM k p JOIN k q ON p.t = q.t;
SELECT count(*), sum(p.id) FROM k p JOIN k q ON p.t = q.e COLLATE "en-x-icu";
SELECT count(*), sum(p.id) FROM k p JOIN k q ON p.y = q.y;
RESET ALL;
-- jsonb, tsvector, gin.
SELECT '{"a":1}'::jsonb < '{"B":1}', '{"b":1,"B":2,"aa":3,"~":4,"é":5}'::jsonb, '"a"'::jsonb < '"B"', jsonb_cmp('"a"', '"B"'), jsonb_cmp('["é"]', E'["e\u0301"]'), jsonb_cmp('{"a":1}', '{"B":1}'), '{"B":1,"a":1}'::jsonb = '{"a":1,"B":1}';
SELECT to_tsvector('simple', E'b B a A ab aB é e\u0301 z ~x a-b'), 'b B a ab'::tsvector, 'z aa B a'::tsvector || 'b:1 A:2'::tsvector, sign(tsvector_cmp('a', 'B')), sign(tsvector_cmp('é', E'e\u0301'));
CREATE INDEX kg ON k USING gin (v);
SET enable_seqscan = off;
SELECT string_agg(id::text, ',' ORDER BY id) FROM k WHERE v @@ 'a:*';
SELECT string_agg(id::text, ',' ORDER BY id) FROM k WHERE v @@ 'b:* | w:*';
SELECT string_agg(id::text, ',' ORDER BY id) FROM k WHERE v @@ 'é:*';
SELECT string_agg(id::text, ',' ORDER BY id) FROM k WHERE j @> '"a"';
SELECT sign(gin_cmp_tslexeme('a', 'B')), sign(gin_compare_jsonb('a', 'B'));
RESET ALL;
-- ranges, arrays, records, rows, greatest.
SELECT ARRAY['a'] < ARRAY['B'], ARRAY['a' COLLATE "C"] < ARRAY['B'], ROW('a') < ROW('B'), ROW('a' COLLATE "C") < ROW('B'), ROW('a'::text) ~<~ ROW('B'::text), ROW('a'::text, 'x'::text) ~<~ ROW('B'::text, 'x'::text), greatest('a', 'B'), greatest('a' COLLATE "C", 'B'), 'a' BETWEEN 'A' AND 'B', 'a' ~<~ ANY (ARRAY['B', 'c']), 'a'::text ~<~ ALL (ARRAY['B', 'c']);
SELECT 'a'::text ~<~ 'B', 'a'::bpchar ~<~ 'B', 'a'::varchar ~>~ 'B', 'a'::name < 'B', 'a'::name::text < 'B';
\c postgres
DROP DATABASE locale_bytes;
