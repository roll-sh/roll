-- An index under a key's own collation orders a grouping and a DISTINCT (agent 361): build_index_pathkeys
-- gives an index column a pathkey of the grouping's when the column is keyed under the collation the key
-- groups by, whatever that collation sorts by ("en-x-icu" doesn't sort by bytes). roll kept an index's
-- order for a grouping only when its key sorted by bytes, so a column of a collation of its own was sorted
-- from a Seq Scan; and it took an index keyed under another collation than the column's (`d COLLATE "C"`
-- for `GROUP BY d`), which is no pathkey of the grouping's.
CREATE COLLATION a361x_ci (provider = icu, locale = '@colStrength=secondary', deterministic = false);
CREATE TABLE a361x_t (id int, y text COLLATE "en-x-icu", c text COLLATE "C", d text, n text COLLATE a361x_ci, z text COLLATE "en-x-icu") WITH (autovacuum_enabled = off);
INSERT INTO a361x_t SELECT i, (ARRAY['b','A','a','B','c','C'])[1 + i % 6] || (i % 40), 'B' || (i % 9), 'd' || (i % 50), (ARRAY['ab','AB','Ab','cd','CD','ef'])[1 + i % 6] || (i % 7), (ARRAY['q','Q','r','R'])[1 + i % 4] || (i % 11) FROM generate_series(1, 3000) i;
CREATE INDEX a361x_t_y ON a361x_t (y);
CREATE INDEX a361x_t_c ON a361x_t (c);
CREATE INDEX a361x_t_dc ON a361x_t (d COLLATE "C");
CREATE INDEX a361x_t_n ON a361x_t (n);
CREATE INDEX a361x_t_zc ON a361x_t (z COLLATE "C");
ANALYZE a361x_t;
SET max_parallel_workers_per_gather = 0;
SET enable_hashagg = off;
-- A DISTINCT and a grouping of a column of "en-x-icu" over its index, forward and backward.
EXPLAIN SELECT DISTINCT y FROM a361x_t;
SELECT md5(string_agg(y, ',')) FROM (SELECT DISTINCT y FROM a361x_t) s;
SELECT DISTINCT y FROM a361x_t LIMIT 6;
EXPLAIN SELECT DISTINCT y FROM a361x_t ORDER BY y;
SELECT md5(string_agg(y, ',')) FROM (SELECT DISTINCT y FROM a361x_t ORDER BY y) s;
EXPLAIN SELECT DISTINCT y FROM a361x_t ORDER BY y DESC;
SELECT md5(string_agg(y, ',')) FROM (SELECT DISTINCT y FROM a361x_t ORDER BY y DESC) s;
EXPLAIN SELECT y, count(*) FROM a361x_t GROUP BY y;
SELECT md5(string_agg(y || k::text, ',')) FROM (SELECT y, count(*) AS k FROM a361x_t GROUP BY y) s;
EXPLAIN SELECT y, count(*) FROM a361x_t GROUP BY y ORDER BY y DESC;
SELECT md5(string_agg(y || k::text, ',')) FROM (SELECT y, count(*) AS k FROM a361x_t GROUP BY y ORDER BY y DESC) s;
SELECT y, count(*) FROM a361x_t GROUP BY y ORDER BY y DESC LIMIT 5;
EXPLAIN SELECT y, count(*), min(id) FROM a361x_t WHERE y > 'b' GROUP BY y;
SELECT md5(string_agg(y || k::text || m::text, ',')) FROM (SELECT y, count(*) AS k, min(id) AS m FROM a361x_t WHERE y > 'b' GROUP BY y) s;
-- The index leading the keys: the rest sorted within its runs.
EXPLAIN SELECT DISTINCT y, id FROM a361x_t LIMIT 5;
SELECT DISTINCT y, id FROM a361x_t ORDER BY y, id LIMIT 5;
EXPLAIN SELECT y, id, count(*) FROM a361x_t GROUP BY y, id ORDER BY y, id LIMIT 5;
SELECT y, id, count(*) FROM a361x_t GROUP BY y, id ORDER BY y, id LIMIT 5;
-- A column of "C" over its index, as before.
EXPLAIN SELECT DISTINCT c FROM a361x_t;
SELECT DISTINCT c FROM a361x_t;
EXPLAIN SELECT c, count(*) FROM a361x_t GROUP BY c;
SELECT c, count(*) FROM a361x_t GROUP BY c;
-- An index keyed under another collation than the column's is no order of its grouping: a column of the
-- default with an index under "C", one of "en-x-icu" with an index under "C".
EXPLAIN SELECT DISTINCT d FROM a361x_t;
SELECT md5(string_agg(d, ',')) FROM (SELECT DISTINCT d FROM a361x_t) s;
EXPLAIN SELECT d, count(*) FROM a361x_t GROUP BY d;
SELECT md5(string_agg(d || k::text, ',')) FROM (SELECT d, count(*) AS k FROM a361x_t GROUP BY d) s;
EXPLAIN SELECT DISTINCT z FROM a361x_t;
SELECT md5(string_agg(z, ',')) FROM (SELECT DISTINCT z FROM a361x_t) s;
EXPLAIN SELECT z, count(*) FROM a361x_t GROUP BY z;
SELECT md5(string_agg(z || k::text, ',')) FROM (SELECT z, count(*) AS k FROM a361x_t GROUP BY z) s;
SET enable_seqscan = off;
EXPLAIN SELECT DISTINCT d FROM a361x_t;
EXPLAIN SELECT d, count(*) FROM a361x_t GROUP BY d;
EXPLAIN SELECT DISTINCT z FROM a361x_t;
EXPLAIN SELECT z, count(*) FROM a361x_t GROUP BY z;
SELECT md5(string_agg(z || k::text, ',')) FROM (SELECT z, count(*) AS k FROM a361x_t GROUP BY z) s;
RESET enable_seqscan;
-- A column of a nondeterministic collation: the values it finds equal are one group (results; its plans are
-- not PostgreSQL's yet, in HANDOFF).
SELECT count(*), md5(string_agg(lower(n), ',')) FROM (SELECT DISTINCT n FROM a361x_t) s;
SELECT count(*), md5(string_agg(lower(n) || k::text, ',')) FROM (SELECT n, count(*) AS k FROM a361x_t GROUP BY n) s;
SELECT lower(n), count(*) FROM (SELECT n FROM a361x_t GROUP BY n ORDER BY n DESC) s GROUP BY 1 ORDER BY 1 LIMIT 4;
-- Both indexes on one column: the one under the column's collation.
CREATE INDEX a361x_t_z ON a361x_t (z);
EXPLAIN SELECT DISTINCT z FROM a361x_t;
EXPLAIN SELECT z, count(*) FROM a361x_t GROUP BY z ORDER BY z DESC;
SELECT md5(string_agg(z || k::text, ',')) FROM (SELECT z, count(*) AS k FROM a361x_t GROUP BY z ORDER BY z DESC) s;
-- With hashing on, by cost.
RESET enable_hashagg;
EXPLAIN SELECT DISTINCT y FROM a361x_t;
EXPLAIN SELECT y, count(*) FROM a361x_t GROUP BY y;
EXPLAIN SELECT y, count(*) FROM a361x_t GROUP BY y ORDER BY y;
EXPLAIN SELECT y, count(*) FROM a361x_t GROUP BY y ORDER BY y LIMIT 3;
-- A subquery's grouping in its index's order, for the query above.
EXPLAIN SELECT y, c FROM (SELECT y, count(*) AS c FROM a361x_t GROUP BY y) s ORDER BY y;
SELECT y, c FROM (SELECT y, count(*) AS c FROM a361x_t GROUP BY y) s ORDER BY y LIMIT 4;
SET enable_hashagg = off;
EXPLAIN SELECT y, c FROM (SELECT y, count(*) AS c FROM a361x_t GROUP BY y) s ORDER BY y;
EXPLAIN SELECT y, c FROM (SELECT y, count(*) AS c FROM a361x_t GROUP BY y OFFSET 0) s WHERE c > 20 ORDER BY y;
RESET enable_hashagg;
SELECT DISTINCT y FROM a361x_t ORDER BY y LIMIT 3;
DROP TABLE a361x_t;
DROP COLLATION a361x_ci;
