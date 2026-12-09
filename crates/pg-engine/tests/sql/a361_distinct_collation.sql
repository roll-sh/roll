-- A sorted DISTINCT's and a set operation's sorts order each column under its collation (agent 361): the Sort
-- PostgreSQL puts under a Unique or a SetOp sorts a column of a collation of its own by that collation (shown,
-- `Sort Key: y COLLATE "en-x-icu"`: show_sortorder_options names every collation but the default), an enum by
-- its labels' places. The rows came out in the bytes' order and an enum's in its labels' text's; the key was
-- shown bare, so an ORDER BY of the same column above sorted the distinct rows again.
CREATE TYPE a361d_mood AS ENUM ('sad', 'ok', 'happy', 'angry');
CREATE TABLE a361d_t (id int, y text COLLATE "en-x-icu", c text COLLATE "C", p text, m a361d_mood) WITH (autovacuum_enabled = off);
INSERT INTO a361d_t SELECT i, (ARRAY['b','A','a','B','c','C'])[1 + i % 6] || (i % 40), (ARRAY['b','A','a','B'])[1 + i % 4] || (i % 9), (ARRAY['b','A','a','B'])[1 + i % 4] || (i % 5), (ARRAY['sad','ok','happy','angry'])[1 + i % 4]::a361d_mood FROM generate_series(1, 3000) i;
CREATE TABLE a361d_u (id int, y text COLLATE "en-x-icu", c text COLLATE "C") WITH (autovacuum_enabled = off);
INSERT INTO a361d_u SELECT i, (ARRAY['b','A','a','B','d','D'])[1 + i % 6] || (i % 30), 'B' || (i % 5) FROM generate_series(1, 2000) i;
ANALYZE a361d_t;
ANALYZE a361d_u;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
-- DISTINCT: one column, two of different collations, a column of the default, a subquery's, a computed one.
EXPLAIN (COSTS OFF) SELECT DISTINCT y FROM a361d_t;
SELECT md5(string_agg(y, ',')) FROM (SELECT DISTINCT y FROM a361d_t) s;
SELECT DISTINCT y FROM a361d_t LIMIT 6;
EXPLAIN (COSTS OFF) SELECT DISTINCT y, c FROM a361d_t;
SELECT md5(string_agg(y || c, ',')) FROM (SELECT DISTINCT y, c FROM a361d_t) s;
EXPLAIN (COSTS OFF) SELECT DISTINCT c FROM a361d_t;
SELECT md5(string_agg(c, ',')) FROM (SELECT DISTINCT c FROM a361d_t) s;
EXPLAIN (COSTS OFF) SELECT DISTINCT p FROM a361d_t;
SELECT md5(string_agg(p, ',')) FROM (SELECT DISTINCT p FROM a361d_t) s;
EXPLAIN (COSTS OFF) SELECT DISTINCT y FROM (SELECT y, id FROM a361d_t OFFSET 0) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT DISTINCT y FROM (SELECT y, id FROM a361d_t OFFSET 0) s) q;
EXPLAIN (COSTS OFF) SELECT DISTINCT upper(y) FROM a361d_t;
-- The distinct rows sorted whole first (a numeric beside the column: values equal but not the same).
EXPLAIN (COSTS OFF) SELECT DISTINCT y, (id % 3)::numeric FROM a361d_t;
SELECT md5(string_agg(y || n::text, ',')) FROM (SELECT DISTINCT y, (id % 3)::numeric AS n FROM a361d_t) s;
-- An enum.
EXPLAIN (COSTS OFF) SELECT DISTINCT m FROM a361d_t;
SELECT DISTINCT m FROM a361d_t;
SELECT m FROM a361d_t UNION SELECT 'ok'::a361d_mood;
SELECT m FROM a361d_t INTERSECT SELECT m FROM a361d_t WHERE id < 3;
-- Set operations.
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t UNION SELECT y FROM a361d_u;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t UNION SELECT y FROM a361d_u) s;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t INTERSECT SELECT y FROM a361d_u;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t INTERSECT SELECT y FROM a361d_u) s;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t EXCEPT SELECT y FROM a361d_u;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t EXCEPT SELECT y FROM a361d_u) s;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t UNION SELECT y FROM a361d_u UNION SELECT y FROM a361d_t WHERE id < 10;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t UNION SELECT y FROM a361d_u UNION SELECT y FROM a361d_t WHERE id < 10) s;
EXPLAIN (COSTS OFF) SELECT y, c FROM a361d_t UNION SELECT y, c FROM a361d_u;
-- Arms of different collations have none to sort by.
SELECT y FROM a361d_t UNION SELECT c FROM a361d_u;
SELECT y FROM a361d_t INTERSECT SELECT c FROM a361d_u;
-- Arms that differ sort under the collation they have in common (select_common_collation): a written one over a
-- column's, a column's own over the default (a literal's, another column's), whichever arm has it.
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t UNION SELECT 'x'::text) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT 'x'::text AS y UNION SELECT y FROM a361d_t) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT y COLLATE "C" AS y FROM a361d_t UNION SELECT y FROM a361d_t) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t UNION SELECT y COLLATE "C" FROM a361d_t) s;
SELECT md5(string_agg(p, ',')) FROM (SELECT p FROM a361d_t UNION SELECT y FROM a361d_t) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t UNION SELECT p FROM a361d_t) s;
SELECT md5(string_agg(p, ',')) FROM (SELECT p FROM a361d_t INTERSECT SELECT y FROM a361d_t) s;
SELECT md5(string_agg(y, ',')) FROM (SELECT y FROM a361d_t EXCEPT SELECT p FROM a361d_t WHERE id < 100) s;
SELECT y COLLATE "C" FROM a361d_t UNION SELECT y COLLATE "en-x-icu" FROM a361d_t;
-- An ORDER BY of the same column reads the distinct rows' order, and leads their sort when it descends.
EXPLAIN (COSTS OFF) SELECT DISTINCT y FROM a361d_t ORDER BY y;
SELECT y FROM (SELECT DISTINCT y FROM a361d_t ORDER BY y) s LIMIT 5;
EXPLAIN (COSTS OFF) SELECT DISTINCT y FROM a361d_t ORDER BY y DESC;
SELECT y FROM (SELECT DISTINCT y FROM a361d_t ORDER BY y DESC) s LIMIT 5;
EXPLAIN (COSTS OFF) SELECT DISTINCT y, c FROM a361d_t ORDER BY y DESC, c;
SELECT md5(string_agg(y || c, ',')) FROM (SELECT DISTINCT y, c FROM a361d_t ORDER BY y DESC, c) s;
EXPLAIN (COSTS OFF) SELECT DISTINCT y, id FROM a361d_t ORDER BY y, id LIMIT 5;
SELECT DISTINCT y, id FROM a361d_t ORDER BY y, id LIMIT 5;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t UNION SELECT y FROM a361d_u ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t INTERSECT SELECT y FROM a361d_u ORDER BY 1;
SELECT y FROM a361d_t INTERSECT SELECT y FROM a361d_u ORDER BY 1 LIMIT 5;
-- Hashed, nothing sorts.
RESET enable_hashagg;
EXPLAIN (COSTS OFF) SELECT DISTINCT y FROM a361d_t;
EXPLAIN (COSTS OFF) SELECT y FROM a361d_t UNION SELECT y FROM a361d_u;
SELECT count(*) FROM (SELECT DISTINCT y FROM a361d_t) s;
RESET max_parallel_workers_per_gather;
DROP TABLE a361d_t, a361d_u;
DROP TYPE a361d_mood;
