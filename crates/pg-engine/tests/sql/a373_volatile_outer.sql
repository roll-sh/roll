-- A volatile condition that reads no column, in a sub-select under a LEFT or RIGHT JOIN: the join's, when the sub-select has one FROM item
CREATE TABLE b (id int, x int); INSERT INTO b SELECT i, i % 4 FROM generate_series(1, 20) i; CREATE TABLE c (k int, o int); INSERT INTO c SELECT i, i FROM generate_series(1, 3) i; ANALYZE b, c; CREATE SEQUENCE s; SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION t(q text) RETURNS text LANGUAGE plpgsql AS $$DECLARE r text; BEGIN PERFORM setval('s', 100); EXECUTE 'SELECT md5(string_agg(z::text, '' '' ORDER BY z::text)) FROM (' || q || ') z' INTO r; RETURN (pg_sequence_last_value('s') - 100) || ' calls ' || left(r, 6); END$$;
CREATE VIEW w AS SELECT k, o FROM c WHERE nextval('s') % 2 = 0;
-- 1 ON itself
SELECT t($$SELECT b.id, c.k FROM b LEFT JOIN c ON k = b.x AND nextval('s') % 2 = 0$$);
-- 2 one table; two joined; two with a comma
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT c.k FROM c JOIN c d ON c.k = d.k WHERE nextval('s') % 2 = 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT c.k FROM c, c d WHERE c.k = d.k AND nextval('s') % 2 = 0) l ON k = b.x$$);
-- 3 RIGHT, FULL, a view, nested once more, a comma around it
SELECT t($$SELECT b.id, l.k FROM (SELECT k FROM c WHERE nextval('s') % 2 = 0) l RIGHT JOIN b ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM (SELECT k FROM c WHERE nextval('s') % 2 = 0) l FULL JOIN b ON k = b.x$$);
SELECT t($$SELECT b.id, w.k FROM b LEFT JOIN w ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM (SELECT k, o FROM c WHERE nextval('s') % 2 = 0) z WHERE o > 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT z.k FROM (SELECT k, o FROM c WHERE nextval('s') % 2 = 0) z, c d WHERE d.k = z.k) l ON k = b.x$$);
-- 4 with a column; in the list of an OR; in a sub-select; the preserved side
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE o * nextval('s') % 2 = 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0 OR o = 2) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE (SELECT nextval('s')) % 2 = 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM (SELECT id, x FROM b WHERE nextval('s') % 2 = 0) b LEFT JOIN c l ON k = b.x$$);
-- 5 LATERAL
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN LATERAL (SELECT k FROM c WHERE k = b.x AND nextval('s') % 2 = 0) l ON true$$);
SELECT t($$SELECT b.id, l.v FROM b LEFT JOIN LATERAL (SELECT * FROM generate_series(1, 3) v WHERE v = b.x AND nextval('s') % 2 = 0) l ON true$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN LATERAL (SELECT k + b.id AS k FROM c WHERE nextval('s') % 2 = 0) l ON true$$);
-- 6 kept apart: OFFSET 0; an inner join above an outer one; inside an inner join beside an outer one
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0 OFFSET 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0) l ON k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b LEFT JOIN (c e JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0) l USING (k)) ON e.k = b.x$$);
-- 7 beside an EXISTS, NOT EXISTS or IN that is a join of the sub-select's: below that join, and still the scan's when the join is of a table with itself over its key and goes away; beside one that isn't a join: the outer join's
CREATE TABLE b7 (id int, x int); INSERT INTO b7 SELECT i, i % 5 FROM generate_series(1, 12) i; CREATE TABLE c7 (k int, o int); INSERT INTO c7 SELECT i % 4, i FROM generate_series(1, 4) i; CREATE TABLE cp (k int PRIMARY KEY, o int); INSERT INTO cp SELECT k, o FROM c7;
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM cp c WHERE nextval('s') % 2 = 0 AND EXISTS (SELECT 1 FROM cp d WHERE d.k = c.k)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 c WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM c7 d WHERE d.k = c.k + 9)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM cp c WHERE nextval('s') % 2 = 0 AND k IN (SELECT d.k FROM cp d)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM (SELECT k, o FROM cp c WHERE nextval('s') % 2 = 0 AND EXISTS (SELECT 1 FROM cp d WHERE d.k = c.k)) l RIGHT JOIN b7 b ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM (SELECT k, o FROM cp c WHERE nextval('s') % 2 = 0) z WHERE EXISTS (SELECT 1 FROM cp d WHERE d.k = z.k)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 c WHERE nextval('s') % 2 = 0 AND EXISTS (SELECT 1 FROM c7 d WHERE d.k = 2)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 c WHERE nextval('s') % 2 = 0 AND (EXISTS (SELECT 1 FROM cp d WHERE d.k = c.k) OR k > 5)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 c WHERE nextval('s') % 2 = 0 AND k NOT IN (SELECT d.k + 9 FROM c7 d)) l ON l.k = b.x$$);
-- 8 the outer join becomes an anti join: back in the sub-select's scan, the ON clause's own stay the join's
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM cp WHERE nextval('s') % 2 = 0) l ON l.k = b.x WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN cp l ON l.k = b.x AND nextval('s') % 2 = 0 WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM cp WHERE nextval('s') % 2 = 0 AND o > 0) l ON l.k = b.x AND nextval('s') % 3 > 0 WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM (SELECT k FROM cp WHERE nextval('s') % 2 = 0) l RIGHT JOIN b7 b ON l.k = b.x WHERE l.k IS NULL$$);
SELECT t($$SELECT * FROM (SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM (SELECT * FROM c7 WHERE nextval('s') > 0) z) l ON l.k = b.x) q WHERE q.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN LATERAL (SELECT k FROM cp WHERE k = b.x AND nextval('s') % 2 = 0) l ON true WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM generate_series(1, 3) k WHERE nextval('s') % 2 = 0) l ON l.k = b.x WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM cp WHERE nextval('s') % 2 = 0) l ON l.k = b.x WHERE l.k > 0$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM cp WHERE nextval('s') % 2 = 0 AND k > 0 AND k * nextval('s') > 0) l ON l.k = b.x WHERE l.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM cp WHERE k * nextval('s') % 3 > 0 AND nextval('s') % 2 = 0 AND o * nextval('s') > 0) l ON l.k = b.x WHERE l.k IS NULL$$);
SELECT t($$SELECT q.id FROM (SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM cp WHERE nextval('s') % 2 = 0) l ON l.k = b.x) q JOIN b7 y ON y.id = q.id WHERE q.k IS NULL$$);
SELECT t($$SELECT q.id FROM (SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k FROM cp WHERE nextval('s') % 2 = 0) l ON l.k = b.x LEFT JOIN c7 m ON m.k = b.id AND nextval('s') % 2 = 0) q WHERE q.k IS NULL$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT d.k, c.o FROM cp c RIGHT JOIN cp d ON d.k = c.k + 1 WHERE nextval('s') % 2 = 0) l ON l.k = b.x WHERE l.k IS NULL$$);
EXPLAIN (COSTS OFF) SELECT b.id, l.k FROM b LEFT JOIN (SELECT k FROM c WHERE nextval('s') % 2 = 0) l ON l.k = b.x AND nextval('s') % 3 > 0 WHERE l.k IS NULL;
-- 9 beside a NOT EXISTS or EXISTS whose own WHERE folds to a constant: a join in 18.6 all the same, nothing rises
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM cp d WHERE d.k = z.k AND false)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM cp d WHERE d.k = z.k AND 1 = 2)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM cp d WHERE d.k = z.k AND NULL)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND EXISTS (SELECT 1 FROM cp d WHERE d.k = z.k OR true)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM cp d WHERE d.k = 1 AND d.k = 2 AND d.o = z.k)) l ON l.k = b.x$$);
SELECT t($$SELECT b.id, l.k FROM b7 b LEFT JOIN (SELECT k, o FROM c7 z WHERE nextval('s') % 2 = 0 AND NOT EXISTS (SELECT 1 FROM cp d WHERE false)) l ON l.k = b.x$$);
