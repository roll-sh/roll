-- A sub-select planned apart that locks nothing has no LockRows, and set-returning functions over rows that carry their keys return their values
CREATE TABLE t (id int PRIMARY KEY, v int);
INSERT INTO t VALUES (1, 1), (2, 2), (3, 3);
CREATE TABLE f (k int, id int);
INSERT INTO f VALUES (1, 1), (2, 2), (3, 3), (2, 9), (3, 4);
CREATE VIEW vg AS SELECT k, max(id) id FROM f GROUP BY k;
SELECT id FROM t WHERE id IN (SELECT generate_series(1, 2) FROM vg q, f WHERE q.id >= t.id) ORDER BY 1 FOR UPDATE;
SELECT id FROM t WHERE id IN (SELECT generate_series(1, 2) FROM vg q, f) ORDER BY 1 FOR UPDATE SKIP LOCKED;
SELECT id FROM t WHERE id IN (SELECT generate_series(q.k, q.k + 1) FROM (SELECT DISTINCT k FROM f) q JOIN f ON f.k = q.k WHERE q.k < t.id) ORDER BY 1 FOR UPDATE OF t;
SELECT id FROM t WHERE id IN (SELECT generate_series(1, 2) FROM vg q, (SELECT id FROM f WHERE id < 3 FOR UPDATE) z) ORDER BY 1 FOR UPDATE;
SELECT t.id, g FROM t, (SELECT generate_series(1, 2) g FROM vg q, (SELECT id FROM f WHERE id < 3 FOR UPDATE) z OFFSET 0) s WHERE s.g = t.id ORDER BY 1, 2 FOR UPDATE OF t;
EXPLAIN (COSTS OFF) SELECT id FROM t WHERE id IN (SELECT generate_series(1, 2) FROM vg q, f WHERE q.id >= t.id) FOR UPDATE;
EXPLAIN (COSTS OFF) SELECT * FROM t, (SELECT q.id i FROM vg q, f OFFSET 0) s WHERE s.i = t.id FOR UPDATE OF t;
EXPLAIN (COSTS OFF) SELECT * FROM t, (SELECT q.id i FROM (SELECT id FROM f OFFSET 0) q, f OFFSET 0) s WHERE s.i = t.id FOR UPDATE;
