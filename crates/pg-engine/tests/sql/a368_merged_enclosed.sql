-- Self-join elimination puts one scan's conditions into the other's, which may be inside a join that passes it a row: the values of
-- the queries around are one row further out there. Too few rows, or too many, where they were read from the join's row instead.
CREATE TABLE rn_n (x int, y int);
INSERT INTO rn_n VALUES (1, 7), (9, 0), (3, 3), (2, NULL);
CREATE TABLE rn_b (id int PRIMARY KEY);
INSERT INTO rn_b SELECT generate_series(1, 9);
CREATE TABLE rn_r (id int PRIMARY KEY, x int);
INSERT INTO rn_r SELECT i, i % 7 FROM generate_series(1, 10) i;
CREATE FUNCTION rn_vf(int) RETURNS bool LANGUAGE plpgsql AS 'BEGIN RETURN true; END';
ANALYZE rn_n, rn_b, rn_r;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0 AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0 AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0 AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0 AND NOT EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i, l.v FROM rn_n n JOIN LATERAL (SELECT q.id i, (SELECT n.x * 100 + n.y WHERE rn_vf(q.id)) v FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.x < n.x) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.x = n.x) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.id = n.x) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.id IN (n.x, n.y)) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT n.y WHERE rn_vf(q.id)) > 2) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND EXISTS (SELECT 1 FROM rn_b z WHERE z.id = q.id AND z.id <= n.y)) l ON true ORDER BY 1, 2;
SELECT n.x, (SELECT string_agg(q.id::text, ',' ORDER BY q.id) FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.x < n.x AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) FROM rn_n n ORDER BY 1;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_seqscan = off;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT count(*) FROM rn_b b WHERE b.id <> q.id) > 0 AND EXISTS (SELECT WHERE n.x <= n.y AND rn_vf(q.id))) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.id = n.x) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND q.id IN (n.x, n.y)) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND (SELECT n.y WHERE rn_vf(q.id)) > 2) l ON true ORDER BY 1, 2;
SELECT n.x, l.i FROM rn_n n JOIN LATERAL (SELECT q.id i FROM rn_r q RIGHT JOIN rn_b m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_b WHERE 99 > n.x) AND EXISTS (SELECT 1 FROM rn_r e WHERE e.id = q.id AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_b b WHERE b.id <> e.id) > 0) AND EXISTS (SELECT 1 FROM rn_b z WHERE z.id = q.id AND z.id <= n.y)) l ON true ORDER BY 1, 2;
RESET enable_seqscan;
SELECT n.x, n.y, l.i FROM rn_n n JOIN LATERAL (SELECT e.id i FROM rn_b m JOIN LATERAL (SELECT * FROM rn_r WHERE id = m.id OFFSET 0) o ON true JOIN rn_r e ON e.id = m.id AND e.x = n.x JOIN rn_r q ON q.id = e.id AND q.x = n.x) l ON true ORDER BY 1, 2, 3;
SELECT n.x, n.y, l.i FROM rn_n n JOIN LATERAL (SELECT e.id i FROM rn_b m JOIN LATERAL (SELECT * FROM rn_r WHERE id = m.id OFFSET 0) o ON true JOIN rn_r e ON e.id = m.id AND e.x = n.x JOIN rn_r q ON q.id = e.id AND q.x = n.y) l ON true ORDER BY 1, 2, 3;
SELECT n.x, n.y, l.i FROM rn_n n JOIN LATERAL (SELECT e.id i FROM rn_b m JOIN LATERAL (SELECT * FROM rn_r WHERE id = m.id OFFSET 0) o ON true JOIN rn_r e ON e.id = m.id AND e.x = m.id JOIN rn_r q ON q.id = e.id AND q.x = n.x) l ON true ORDER BY 1, 2, 3;
-- No self-join: the key's second column is another value of the row around in either scan, though they are written the same once each
-- scan reads its own row around.
CREATE TABLE rn_m (id int PRIMARY KEY, z int);
INSERT INTO rn_m SELECT i, 1 + i % 3 FROM generate_series(1, 9) i;
CREATE TABLE rn_k (id int, s int, x int, PRIMARY KEY (id, s));
INSERT INTO rn_k SELECT i, s, (i * s) % 5 FROM generate_series(1, 9) i, generate_series(1, 3) s WHERE (i + s) % 4 > 0;
TRUNCATE rn_n;
INSERT INTO rn_n VALUES (1, 2), (2, 1), (1, 1), (3, 2);
ANALYZE rn_n, rn_m, rn_k;
RESET enable_hashjoin;
RESET enable_mergejoin;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_n n JOIN LATERAL (SELECT q.id i, q.s, e.x FROM rn_m m JOIN LATERAL (SELECT * FROM rn_k e WHERE e.id = m.id AND e.s = n.y AND (SELECT count(*) FROM rn_m b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_k q ON q.id = e.id AND q.s = n.x) l ON true) z ORDER BY 1, 2, 3, 4, 5;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_n n JOIN LATERAL (SELECT q.id i, q.s, e.x FROM rn_m m JOIN LATERAL (SELECT * FROM rn_k e WHERE e.id = m.id AND e.s = n.y AND (SELECT count(*) FROM rn_m b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_k q ON q.id = e.id AND q.s = n.y) l ON true) z ORDER BY 1, 2, 3, 4, 5;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_n n JOIN LATERAL (SELECT q.id i, q.s, m.z FROM rn_k q RIGHT JOIN rn_m m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_m WHERE 99 > n.x) AND q.s = n.x AND EXISTS (SELECT 1 FROM rn_k e WHERE e.id = q.id AND e.s = m.z AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_m b WHERE b.id <> e.id) > 0)) l ON true) z ORDER BY 1, 2, 3, 4, 5;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_n n JOIN LATERAL (SELECT q.id i, q.s, m.z FROM rn_k q RIGHT JOIN rn_m m ON m.id = q.id WHERE EXISTS (SELECT 1 FROM rn_m WHERE 99 > n.x) AND q.s = n.y AND EXISTS (SELECT 1 FROM rn_k e WHERE e.id = q.id AND e.s = m.z AND 10 <= q.x + 99 AND (SELECT count(*) FROM rn_m b WHERE b.id <> e.id) > 0)) l ON true) z ORDER BY 1, 2, 3, 4, 5;
-- The same where the key's second column is compared with an expression over the scan's own row and one of the row around: equal as text,
-- they made one class of the two scans' columns.
CREATE TABLE rn_w (id int, s int, x int, w int, PRIMARY KEY (id, s));
INSERT INTO rn_w SELECT i, j, i + j, i + 2 FROM generate_series(1, 4) i, generate_series(1, 4) j;
CREATE TABLE rn_c (id int PRIMARY KEY, z int);
INSERT INTO rn_c SELECT i, i FROM generate_series(1, 4) i;
CREATE TABLE rn_v (x int, y int);
INSERT INTO rn_v VALUES (1, 2), (2, 2), (3, 1), (2, 3);
ANALYZE rn_w, rn_c, rn_v;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_v n JOIN LATERAL (SELECT e.id, e.s, q.s qs, m.id mid FROM rn_c m JOIN LATERAL (SELECT * FROM rn_w e WHERE e.id = m.id AND e.s = e.w - n.x AND (SELECT count(*) FROM rn_c b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_c m2 ON m2.id = e.s JOIN rn_w q ON q.id = e.id AND q.s = e.w - n.y) l ON true ORDER BY 1, 2, 3, 4, 5, 6) z ORDER BY 1, 2, 3, 4, 5, 6;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_v n JOIN LATERAL (SELECT e.id, e.s, q.s qs, m.id mid FROM rn_c m2, rn_c m JOIN LATERAL (SELECT * FROM rn_w e WHERE e.id = m.id AND e.s = e.w - n.x AND (SELECT count(*) FROM rn_c b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_w q ON q.id = e.id AND q.s = e.w - n.y WHERE e.s = m2.id) l ON true ORDER BY 1, 2, 3, 4, 5, 6) z ORDER BY 1, 2, 3, 4, 5, 6;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_v n JOIN LATERAL (SELECT e.id, e.s, q.s qs, m.id mid FROM rn_c m JOIN LATERAL (SELECT * FROM rn_w e WHERE e.id = m.id AND e.w - n.x = e.s AND (SELECT count(*) FROM rn_c b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_c m2 ON m2.id = e.s JOIN rn_w q ON q.id = e.id AND e.w - n.y = q.s) l ON true ORDER BY 1, 2, 3, 4, 5, 6) z ORDER BY 1, 2, 3, 4, 5, 6;
SELECT * FROM (SELECT n.x, n.y, l.* FROM rn_v n JOIN LATERAL (SELECT e.id, e.s, q.s qs, m.id mid FROM rn_c m JOIN LATERAL (SELECT * FROM rn_w e WHERE e.id = m.id AND e.s + n.x = e.w AND (SELECT count(*) FROM rn_c b WHERE b.id <> e.id AND b.z <= n.y + 5) > 0) e ON true JOIN rn_c m2 ON m2.id = e.s JOIN rn_w q ON q.id = e.id AND e.w = q.s + n.y) l ON true ORDER BY 1, 2, 3, 4, 5, 6) z ORDER BY 1, 2, 3, 4, 5, 6;
DROP TABLE rn_n, rn_b, rn_r, rn_m, rn_k, rn_w, rn_c, rn_v;
DROP FUNCTION rn_vf(int);
