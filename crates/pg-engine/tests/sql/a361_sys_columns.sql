-- A system column anywhere in a statement (agent 361). The tables' scans carry ctid, xmin, cmin, xmax and
-- cmax when the statement names one, and what decided that walked the statement with pg_query's walk for
-- table names, which leaves most expression children out. roll answered `column "ctid" does not exist` for
-- every statement here that PostgreSQL runs.
CREATE TABLE a361y_t (id int, k int, a int[], j jsonb) WITH (autovacuum_enabled = off);
INSERT INTO a361y_t SELECT i, i % 5, ARRAY[i, i + 1], jsonb_build_object('a', i) FROM generate_series(1, 400) i;
CREATE TABLE a361y_u (id int PRIMARY KEY, v int, t text) WITH (autovacuum_enabled = off);
INSERT INTO a361y_u SELECT i, 0, 'x' FROM generate_series(1, 5) i;
-- An aggregate's FILTER: plain (agent 351's statement first), ordered-set, a window's, an outer table's, with
-- another system column, beside an aggregate's ORDER BY.
SELECT count(*) FILTER (WHERE (ctid::text::point)[0] >= 88) FROM a361y_t;
SELECT count(*) FILTER (WHERE ctid > '(0,50)') FROM a361y_t;
SELECT percentile_disc(0.5) WITHIN GROUP (ORDER BY id) FILTER (WHERE ctid > '(0,50)') FROM a361y_t;
SELECT count(*) FILTER (WHERE ctid > '(0,50)') OVER (PARTITION BY k) FROM a361y_t ORDER BY id LIMIT 1;
SELECT max(id) FILTER (WHERE tableoid = 'a361y_t'::regclass AND cmin IS NOT NULL AND xmin IS NOT NULL) FROM a361y_t;
SELECT string_agg(id::text, ',' ORDER BY id) FILTER (WHERE ctid < '(0,4)') FROM a361y_t;
EXPLAIN (COSTS OFF) SELECT count(*) FILTER (WHERE ctid > '(0,50)') FROM a361y_t;
-- An array constructor, a subscript, a slice, a row holding one.
SELECT ARRAY[ctid] FROM a361y_t ORDER BY id LIMIT 1;
SELECT (ARRAY[ctid::text])[1], ARRAY[[ctid, ctid]] FROM a361y_t ORDER BY id LIMIT 1;
SELECT a[(ctid::text::point)[1]::int] FROM a361y_t ORDER BY id LIMIT 2;
SELECT a[1:(ctid::text::point)[1]::int] FROM a361y_t ORDER BY id LIMIT 2;
SELECT ROW(ARRAY[ctid], 1)::text, NULLIF(ARRAY[ctid], ARRAY['(0,9)'::tid]) FROM a361y_t ORDER BY id LIMIT 1;
SELECT (SELECT ARRAY[t.ctid]) FROM a361y_t t ORDER BY id LIMIT 1;
-- A CASE's argument, a sub-select's test expression, a named argument.
SELECT CASE ctid WHEN '(0,1)' THEN 1 ELSE 0 END FROM a361y_t ORDER BY id LIMIT 2;
SELECT id FROM a361y_t WHERE ctid IN (SELECT '(0,2)'::tid) ORDER BY id;
SELECT id FROM a361y_t WHERE ctid = ANY (SELECT '(0,3)'::tid) ORDER BY id;
SELECT make_interval(secs => (ctid::text::point)[1]) FROM a361y_t ORDER BY id LIMIT 1;
-- Grouping sets, GROUPING(), DISTINCT ON.
SELECT count(*) FROM a361y_t GROUP BY GROUPING SETS ((ctid > '(0,50)'), ()) ORDER BY 1;
SELECT GROUPING(ctid), count(*) FROM a361y_t WHERE id < 3 GROUP BY ROLLUP (ctid) ORDER BY 1, 2;
SELECT count(*) FROM a361y_t WHERE id < 3 GROUP BY CUBE (ctid) ORDER BY 1;
SELECT count(*) FROM a361y_t GROUP BY GROUPING SETS ((k), (k, (ctid::text::point)[0])) ORDER BY 1 DESC LIMIT 1;
SELECT DISTINCT ON ((ctid::text::point)[0]) id FROM a361y_t ORDER BY (ctid::text::point)[0], id;
-- LIMIT, OFFSET, a window frame's offset and a sample's seed: a sub-select of each.
SELECT id FROM a361y_t ORDER BY id LIMIT (SELECT count(ctid) FROM a361y_u WHERE id < 3);
SELECT id FROM a361y_t ORDER BY id OFFSET (SELECT count(ctid) FROM a361y_u) LIMIT 1;
SELECT sum(id) OVER (ORDER BY id ROWS BETWEEN (SELECT count(ctid) FROM a361y_u WHERE id < 3) PRECEDING AND CURRENT ROW) FROM a361y_t ORDER BY id LIMIT 3;
SELECT count(*) FROM a361y_t TABLESAMPLE BERNOULLI (100) REPEATABLE ((SELECT count(ctid) FROM a361y_u));
-- VALUES rows, alone and LATERAL; a function in FROM.
VALUES ('v', (SELECT max(ctid) FROM a361y_u));
SELECT x FROM a361y_t t, LATERAL (VALUES (t.ctid)) v(x) ORDER BY id LIMIT 1;
SELECT x FROM a361y_t t, LATERAL generate_series(1, (t.ctid::text::point)[1]::int) x ORDER BY id, x LIMIT 3;
-- The XML constructors and XMLTABLE.
SELECT xmlelement(NAME a, ctid::text), xmlforest(ctid::text AS c) FROM a361y_t ORDER BY id LIMIT 1;
SELECT xmlelement(NAME a, xmlattributes(ctid::text AS c)) FROM a361y_t ORDER BY id LIMIT 1;
SELECT xmlserialize(CONTENT xmlforest(ctid::text AS c) AS text) FROM a361y_t ORDER BY id LIMIT 1;
SELECT x.* FROM a361y_t t, XMLTABLE('/r' PASSING xmlelement(NAME r, t.ctid::text) COLUMNS c text PATH '.') x ORDER BY id LIMIT 1;
SELECT x.* FROM a361y_t t, XMLTABLE('/r' PASSING ('<r/>'::xml) COLUMNS c text PATH 'x' DEFAULT t.ctid::text) x ORDER BY id LIMIT 1;
-- The SQL/JSON constructors, their aggregates (argument, ORDER BY, FILTER), query functions and JSON_TABLE.
SELECT JSON_OBJECT('c': ctid::text), JSON_ARRAY(ctid::text, id) FROM a361y_t ORDER BY id LIMIT 1;
SELECT JSON_ARRAY(SELECT ctid::text FROM a361y_u ORDER BY id LIMIT 2);
SELECT JSON_OBJECTAGG(id: ctid::text), JSON_ARRAYAGG(ctid::text ORDER BY id) FROM a361y_u;
SELECT JSON_ARRAYAGG(id ORDER BY ctid DESC), JSON_ARRAYAGG(id) FILTER (WHERE ctid > '(0,2)') FROM a361y_u;
SELECT JSON_OBJECTAGG(id: v) FILTER (WHERE ctid > '(0,2)') FROM a361y_u;
SELECT JSON_VALUE(j, '$.a' PASSING ctid::text AS c), JSON_QUERY(jsonb_build_object('c', ctid::text), '$.c') FROM a361y_t ORDER BY id LIMIT 1;
SELECT JSON_EXISTS(j, '$.a ? (@ == $x)' PASSING (ctid::text::point)[1]::int AS x) FROM a361y_t ORDER BY id LIMIT 1;
SELECT ctid::text IS JSON, JSON_SCALAR(ctid::text), JSON_SERIALIZE(JSON_SCALAR(ctid::text)) FROM a361y_t ORDER BY id LIMIT 1;
SELECT JSON(('"' || ctid::text || '"')) FROM a361y_t ORDER BY id LIMIT 1;
SELECT x.* FROM a361y_t t, JSON_TABLE(jsonb_build_object('c', t.ctid::text), '$' COLUMNS (c text PATH '$.c')) x ORDER BY id LIMIT 1;
SELECT x.* FROM a361y_t t, JSON_TABLE(j, '$' PASSING t.ctid::text AS p COLUMNS (c int PATH '$.a')) x ORDER BY id LIMIT 1;
-- Inside other statements: a WITH query, a prepared statement, CREATE TABLE AS, a view, a cursor, COPY.
WITH w AS (SELECT ARRAY[ctid] AS c FROM a361y_u WHERE id = 1) SELECT * FROM w;
PREPARE a361y_p AS SELECT count(*) FILTER (WHERE ctid > '(0,50)') FROM a361y_t;
EXECUTE a361y_p;
DEALLOCATE a361y_p;
CREATE TABLE a361y_c AS SELECT ARRAY[ctid] AS c FROM a361y_u WHERE id = 1;
SELECT * FROM a361y_c;
CREATE VIEW a361y_v AS SELECT count(*) FILTER (WHERE ctid > '(0,2)') AS c FROM a361y_u;
SELECT * FROM a361y_v;
BEGIN;
DECLARE a361y_cur CURSOR FOR SELECT ARRAY[ctid] FROM a361y_u ORDER BY id;
FETCH 2 FROM a361y_cur;
COMMIT;
COPY (SELECT ARRAY[ctid] FROM a361y_u WHERE id = 1) TO STDOUT;
-- INSERT: a VALUES row's sub-select, RETURNING, ON CONFLICT DO UPDATE's SET and WHERE over the existing row's
-- system columns (the excluded row has none).
INSERT INTO a361y_u VALUES (11, (SELECT count(ctid)::int FROM a361y_t), 'i') RETURNING v;
WITH w AS (INSERT INTO a361y_u VALUES (12, 0, 'w') RETURNING ARRAY[ctid::text] AS c) SELECT array_length(c, 1) FROM w;
INSERT INTO a361y_u VALUES (1, 1, 'c') ON CONFLICT (id) DO UPDATE SET v = a361y_u.v + 1 WHERE a361y_u.ctid IS NOT NULL RETURNING v;
INSERT INTO a361y_u VALUES (2, 0, 'c') ON CONFLICT (id) DO UPDATE SET t = a361y_u.ctid::text RETURNING t;
INSERT INTO a361y_u VALUES (3, 0, 'c') ON CONFLICT (id) DO UPDATE SET t = 'u' WHERE a361y_u.xmin IS NOT NULL AND a361y_u.cmin IS NOT NULL RETURNING t;
INSERT INTO a361y_u VALUES (12, 0, 'c') ON CONFLICT (id) DO UPDATE SET t = 'n' WHERE a361y_u.ctid = '(9,9)' RETURNING t;
INSERT INTO a361y_u AS u VALUES (12, 0, 'c') ON CONFLICT (id) DO UPDATE SET v = (u.ctid::text::point)[0]::int + excluded.id, t = u.tableoid::regclass::text RETURNING v, t, (old.ctid::text::point)[0], new.v;
INSERT INTO a361y_u VALUES (3, 0, 'c') ON CONFLICT (id) DO UPDATE SET t = 'e' WHERE excluded.ctid IS NULL RETURNING t;
-- UPDATE: a multiple assignment's sub-select, an assigned subscript. DELETE.
UPDATE a361y_u SET (v, t) = (SELECT 5, a361y_u.ctid::text) WHERE id = 4 RETURNING v, t;
UPDATE a361y_t SET a[(ctid::text::point)[1]::int] = 0 WHERE id = 2 RETURNING a;
DELETE FROM a361y_u WHERE id = 12 AND ARRAY[ctid] IS NOT NULL RETURNING id;
-- MERGE: an action's SET, its source's query, the join condition; a WHEN condition may not name one.
MERGE INTO a361y_u u USING (SELECT 5 AS id) n ON u.id = n.id WHEN MATCHED THEN UPDATE SET t = u.ctid::text RETURNING t;
MERGE INTO a361y_u u USING (SELECT 14 AS id, ctid AS c FROM a361y_t WHERE id = 1) n ON u.id = n.id WHEN NOT MATCHED THEN INSERT VALUES (n.id, 0, n.c::text) RETURNING t;
MERGE INTO a361y_u u USING (SELECT 11 AS id) n ON u.id = n.id AND u.ctid IS NOT NULL WHEN MATCHED THEN DELETE RETURNING u.id;
MERGE INTO a361y_u u USING (SELECT 4 AS id) n ON u.id = n.id WHEN MATCHED AND u.ctid IS NOT NULL THEN UPDATE SET v = 7;
SELECT id, v, t FROM a361y_u ORDER BY id;
DROP VIEW a361y_v;
DROP TABLE a361y_c;
DROP TABLE a361y_u;
DROP TABLE a361y_t;
