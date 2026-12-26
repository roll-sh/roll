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
