-- A sub-select in the filter of a UNION ALL's arm keeps the Result over its inheritance tree's Append
CREATE TABLE h (id int, y int);
CREATE TABLE h1 () INHERITS (h);
INSERT INTO h SELECT g, g % 4 FROM generate_series(1, 4) g;
INSERT INTO h1 SELECT g, g % 4 FROM generate_series(5, 9) g;
CREATE TABLE b (id int, y int);
INSERT INTO b SELECT g, g FROM generate_series(1, 11) g;
CREATE VIEW ub AS SELECT id, y FROM b UNION ALL SELECT id, 1 FROM b;
CREATE FUNCTION st(i int) RETURNS int LANGUAGE plpgsql STABLE AS $$BEGIN RETURN i; END$$;
ANALYZE h, h1, b;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT count(*) FROM b WHERE (b.id, 1) IN (SELECT q.id, st(1) FROM ub q WHERE q.id <= CASE WHEN 1 = ANY (SELECT coalesce(h.y, 2) FROM h WHERE h.id <= 1) THEN 5 ELSE 1 END) OR b.id < 0;
SELECT count(*) FROM b WHERE (b.id, 1) IN (SELECT q.id, st(1) FROM ub q WHERE q.id <= CASE WHEN 1 = ANY (SELECT coalesce(h.y, 2) FROM h WHERE h.id <= 1) THEN 5 ELSE 1 END) OR b.id < 0;
EXPLAIN SELECT id FROM b WHERE id < (SELECT max(coalesce(y, 2)) FROM h) UNION ALL SELECT id FROM b WHERE id IN (SELECT y + 1 FROM h) OR id = 3;
SELECT id FROM b WHERE id < (SELECT max(coalesce(y, 2)) FROM h) UNION ALL SELECT id FROM b WHERE id IN (SELECT y + 1 FROM h) OR id = 3 ORDER BY 1;
-- A sub-select in the filter of a Merge Append's member sorts for itself: its Sort isn't the member's
CREATE TABLE c (id int, y int, z int);
INSERT INTO c SELECT g % 60, g % 13, g FROM generate_series(1, 2000) g;
CREATE INDEX ON c (id);
CREATE TABLE p (id int, y int) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (50);
CREATE TABLE p2 PARTITION OF p DEFAULT;
INSERT INTO p SELECT g, g % 9 FROM generate_series(1, 200) g;
CREATE INDEX ON p (y);
ANALYZE c, p;
EXPLAIN SELECT id, y FROM p WHERE y < (SELECT c.z FROM c WHERE c.y > p.y ORDER BY c.id, c.y LIMIT 1) ORDER BY y LIMIT 3;
SELECT id, y FROM p WHERE y < (SELECT c.z FROM c WHERE c.y > p.y ORDER BY c.id, c.y LIMIT 1) ORDER BY y, id LIMIT 3;
EXPLAIN SELECT id, y FROM p WHERE y < (SELECT c.z FROM c ORDER BY c.id, c.y LIMIT 1) ORDER BY y LIMIT 3;
