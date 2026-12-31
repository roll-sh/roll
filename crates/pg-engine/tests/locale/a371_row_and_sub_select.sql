-- A row compared with a sub-select: each pair under what its two columns derive, whether the sub-select reads the query's columns or not.
CREATE DATABASE locale_rss TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C';
\c locale_rss
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE b(k int, n text, c text COLLATE "C", u text COLLATE "en-US-x-icu", i text COLLATE ci, m name, r text[] COLLATE "C");
INSERT INTO b SELECT g, x, x, x, x, x, ARRAY[x] FROM unnest(ARRAY['b', 'A', 'a', 'B', '_', NULL, 'e']) WITH ORDINALITY z(x, g);
CREATE TABLE a AS SELECT * FROM b;
SELECT (1, 'a'::text) < (SELECT 1, c FROM b WHERE k = 4), 'a'::text < (SELECT c FROM b WHERE k = 4), ROW('a'::text) < (SELECT c FROM b WHERE k = 4);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) < (SELECT 1, c FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) < (SELECT 1, c FROM b WHERE k = 1 AND a.k > 0);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) = (SELECT 1, i FROM b WHERE k = 2);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) = (SELECT 1, i FROM b WHERE k = 2 AND a.k > 0);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) <> (SELECT 1, i FROM b WHERE k = 2);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) >= (SELECT 1, m FROM b WHERE k = 4);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) < (SELECT 1, max(c) FROM b);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, r) < (SELECT 1, r FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n COLLATE "C") < (SELECT 1, u FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n, n) = (SELECT 1, i, c FROM b WHERE k = 2);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, n) < (SELECT 1, coalesce(u, c) FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, i) = (SELECT 1, n FROM b WHERE k = 2);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, c) < (SELECT 1, u FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, c) < (SELECT 1, u FROM b WHERE k = 1 AND a.k > 0);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE (1, c) = (SELECT 1, i FROM b WHERE k = 1);
SELECT string_agg(k::text, ' ' ORDER BY k) FROM a WHERE ROW(c) = (SELECT i FROM b WHERE k = 1);
EXPLAIN (COSTS OFF) SELECT k FROM a WHERE (1, n) < (SELECT 1, c FROM b WHERE k = 1);
