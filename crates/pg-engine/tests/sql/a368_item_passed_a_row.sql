-- A join item of a correlated sub-select whose last side reads an item further left: what the rest of it reads of the query around, its
-- left side's columns and joins and every ON clause, comes from that query's row still.
CREATE TABLE n (id int, x int, y int);
INSERT INTO n SELECT i, i % 5, 6 + i % 4 FROM generate_series(1, 9) i;
CREATE TABLE c (id int PRIMARY KEY, x int, y int);
INSERT INTO c SELECT i, i % 7, i % 11 FROM generate_series(1, 30) i;
CREATE TABLE b (id int PRIMARY KEY, x int, y int);
INSERT INTO b SELECT i, i % 9, i % 5 FROM generate_series(1, 25) i;
ANALYZE n;
ANALYZE c;
ANALYZE b;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(r.w), 0) FROM b z, (SELECT n.y v, c.id FROM c WHERE c.id < 5) q JOIN LATERAL (SELECT z.x w) r ON q.v > r.w) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(r.w), 0) FROM b z, (SELECT n.y v, c.id FROM c WHERE c.id < 5) q LEFT JOIN LATERAL (SELECT z.x w) r ON q.v > r.w) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(r.w), 0) FROM b z JOIN ((SELECT n.y v, c.id FROM c WHERE c.id < 5) q JOIN LATERAL (SELECT z.x w, n.x u) r ON q.v > r.w + r.u) ON z.id < n.y) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON n.x <> n.y - 6) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN b w ON w.id = q.id AND n.x <> 1 JOIN LATERAL (SELECT z.x k) r ON true) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN b w ON w.id = q.id + n.x JOIN LATERAL (SELECT z.x k) r ON r.k > q.x) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q FULL JOIN b w ON w.id = q.id AND w.y = n.x LEFT JOIN LATERAL (SELECT z.x k, n.y u) r ON r.k > q.x AND n.x <> 1) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z JOIN (c q JOIN b w ON w.id = q.id JOIN (SELECT n.x g FROM c WHERE c.id < 3) h ON h.g < w.id JOIN LATERAL (SELECT z.x k) r ON r.k > q.x AND n.x <> 1) ON z.id < n.y) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z JOIN LATERAL (SELECT q.id FROM c q JOIN b w ON w.id = q.id AND w.y < n.y JOIN LATERAL (SELECT z.x k) r ON r.k > q.x) q ON true) FROM n ORDER BY 1;
-- (A clause over one side alone, checked in that side's scan; a value of the row further left in it too.)
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON true JOIN (SELECT id FROM b) h ON h.id <> n.x) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(r.k), 0) FROM b z, c q JOIN LATERAL (VALUES (z.x, n.x)) r(k, v) ON r.v >= q.y LEFT JOIN (SELECT id FROM b) h ON h.id < n.x AND h.id <> n.y) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(h.id), 0) FROM b z JOIN (c q JOIN LATERAL (SELECT z.x k) r ON q.id < n.y JOIN LATERAL (SELECT id FROM b WHERE b.id < z.id) h ON h.id <> n.x) ON true) FROM n ORDER BY 1;
-- (A side that is a join of its own and reads the query around by itself.)
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (b u JOIN c w ON w.id = u.id AND w.y < n.y) ON q.id = u.id) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z JOIN (c q JOIN LATERAL (SELECT z.x k) r ON n.x <> 1 LEFT JOIN ((SELECT n.y v, id FROM b) u JOIN c w ON w.id = u.id AND u.v > 7) ON q.id = u.id) ON z.id < n.y) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x RIGHT JOIN (b u FULL JOIN c w ON w.id = u.id AND w.x = n.x) ON q.id = u.id) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, (b u JOIN (c w JOIN b i ON i.id = w.id AND i.y <> n.x) ON w.id = u.id) JOIN LATERAL (SELECT z.x k, q.id FROM c q) q ON q.id = u.id AND q.k <> n.x) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON EXISTS (SELECT FROM b e WHERE e.id = q.id AND e.y <> n.x) JOIN b u ON u.id = q.id AND u.x <> (SELECT max(e.x) FROM c e WHERE e.y = n.y)) FROM n ORDER BY 1;
-- (A side with a CTE of its own, or one of the sub-select's.)
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, (WITH w AS (SELECT n.y v, c.id FROM c WHERE c.id < 5) SELECT * FROM w) q JOIN LATERAL (SELECT z.x k) r ON q.v > r.k) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (WITH w AS MATERIALIZED (SELECT n.x v, id FROM b) SELECT w.id, o.v FROM w JOIN w o ON o.id = w.id) u ON u.id = q.id AND u.v <> 1) FROM n ORDER BY 1;
SELECT n.id, (WITH w AS (SELECT n.y v, c.id FROM c WHERE c.id < 9) SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, w q JOIN LATERAL (SELECT z.x k, n.x m) r ON r.k <> r.m JOIN w o ON o.id = q.id AND o.v > r.k) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) FROM b z, (SELECT c.id FROM c WHERE EXISTS (SELECT 1 FROM b e WHERE e.id = c.id AND e.x <> n.x)) q JOIN LATERAL (SELECT z.x w) r ON true) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) FROM b z, (SELECT c.id FROM c WHERE NOT EXISTS (SELECT 1 FROM b e WHERE e.id = c.id AND e.x <> n.x)) q JOIN LATERAL (SELECT z.x + e.y w, n.x u FROM b e WHERE e.id = q.id AND e.x <> n.x) r ON r.w > q.id) FROM n ORDER BY 1;
-- (More of a side that is a join of its own: a LATERAL item in it, two deep, a sub-select in its ON clause, one of values from outside alone.)
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (b u JOIN LATERAL (SELECT u.x + n.x v) w ON w.v < 5) ON q.id = u.id) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (b u JOIN (c w JOIN b w2 ON w2.id = w.id AND w2.x <> n.x) ON w.id = u.id) ON q.id = u.id) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (b h JOIN c h2 ON h2.id = h.id AND h2.x < (SELECT n.x + h.id)) ON h.id = q.id) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN LATERAL (SELECT z.x k) r ON r.k > q.x JOIN (c a JOIN b d ON n.x > 1) ON a.id = q.id AND d.id < 4) FROM n ORDER BY 1;
-- (An EXISTS in an inner ON clause, a semi join now, that read a value of another type by a number the side reads another by.)
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, c q JOIN (SELECT id, x::bigint x FROM b) p ON EXISTS (SELECT FROM b e WHERE e.id = p.id AND e.x < p.x + 1) AND q.id < n.y JOIN LATERAL (SELECT z.x k, n.x m) r ON r.k < p.x) FROM n ORDER BY 1;
SELECT n.id, (SELECT count(*) || '/' || coalesce(sum(q.id), 0) FROM b z, (SELECT id, x::bigint x FROM b) p JOIN c q ON EXISTS (SELECT FROM b e WHERE e.id = q.id AND e.x <> p.x) AND q.x < n.y JOIN LATERAL (SELECT z.x k) r ON n.x <> 1) FROM n ORDER BY 1;
