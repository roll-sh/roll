-- What a join's own condition reads is needed of its sides, also where a FROM-less LATERAL item beside it is gone: an index
-- that hasn't the column isn't read alone for it, and a sub-select's output isn't left out.
CREATE TABLE io (id int, y int);
INSERT INTO io VALUES (1, 1), (2, 2), (3, NULL);
CREATE TABLE it (id int, x int);
INSERT INTO it SELECT i, i % 5 FROM generate_series(1, 6) i;
CREATE TABLE iw (id int, x int, y int, pad text);
INSERT INTO iw SELECT i, i % 7, i % 9, repeat('x', 300) FROM generate_series(1, 3000) i;
CREATE INDEX ON iw (y);
VACUUM ANALYZE iw;
ANALYZE io;
ANALYZE it;
SELECT count(*) FROM io o JOIN LATERAL (SELECT FROM it t LEFT JOIN LATERAL (SELECT o.y k) k ON NULL FULL JOIN LATERAL (SELECT coalesce(w.x, o.y) x, w.y FROM iw w) s ON t.x = s.x) q ON true;
SELECT count(*) FROM io o LEFT JOIN LATERAL (SELECT s.x FROM it t LEFT JOIN LATERAL (SELECT o.y k) k ON t.id > 3 FULL JOIN LATERAL (SELECT coalesce(w.x, o.y) x, w.y FROM iw w) s ON t.x = s.x) q ON true;
SELECT count(*) FROM io o JOIN LATERAL (SELECT FROM it t LEFT JOIN LATERAL (SELECT o.y k) k ON NULL FULL JOIN LATERAL (SELECT coalesce(w.x, o.y) x, w.y FROM iw w OFFSET 0) s ON t.x = s.x) q ON true;
SELECT count(*) FROM io o JOIN LATERAL (SELECT FROM (SELECT id, max(x) x FROM iw GROUP BY id) w LEFT JOIN LATERAL (SELECT o.y k) k ON NULL FULL JOIN LATERAL (SELECT coalesce(t.x, o.y) x FROM it t) s ON w.x = s.x) q ON true;
SELECT count(*) FROM io o JOIN LATERAL (SELECT FROM it t LEFT JOIN LATERAL (SELECT o.y k) k ON t.id > 3 FULL JOIN LATERAL (SELECT coalesce(w.x, o.y) x, w.y FROM iw w) s ON t.x = s.x WHERE s.y > 2 OR k.k IS NULL) q ON true;
SELECT o.id, (SELECT count(*) FROM it t LEFT JOIN LATERAL (SELECT o.y k) k ON NULL FULL JOIN LATERAL (SELECT coalesce(w.x, o.y) x, w.y FROM iw w) s ON t.x = s.x) FROM io o ORDER BY 1;
