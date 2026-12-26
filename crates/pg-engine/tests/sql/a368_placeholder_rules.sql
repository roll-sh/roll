-- Where a value handed on is evaluated and a condition over it checked: each statement gives other rows without one of the rules (mutants of the review of cand/a368-11).
CREATE TABLE o (id int, x int);
INSERT INTO o VALUES (1, 1), (2, 2), (3, 3), (4, NULL);
CREATE TABLE t (id int PRIMARY KEY, y int);
INSERT INTO t VALUES (1, 2), (2, 4), (3, 6);
CREATE TABLE u (id int, x int);
INSERT INTO u VALUES (1, 1), (2, 5), (4, 2);
CREATE TABLE z (id int, x int);
INSERT INTO z VALUES (1, 1), (2, 3), (9, 9);
-- A placeholder an inner outer join nulls stays the column in the outer one's condition.
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s RIGHT JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON l.i IS NULL;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s RIGHT JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON coalesce(l.i, 7) > 2;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s RIGHT JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON EXISTS (SELECT 1 FROM z q WHERE q.id = l.i);
-- One of a LATERAL item that didn't match is NULL in the next item.
SELECT o.id, a.v, b.w FROM o LEFT JOIN LATERAL (SELECT o.x + 1 v, t.id FROM t JOIN u ON u.id = t.id) a ON a.v > 99 LEFT JOIN LATERAL (SELECT a.v w, t.id FROM t JOIN u ON true) b ON true;
SELECT o.id, a.v, b.w, c.k FROM o LEFT JOIN LATERAL (SELECT o.x v FROM t JOIN u ON true) a ON a.v = 1 LEFT JOIN LATERAL (SELECT a.v w FROM t JOIN u ON true) b ON b.w IS NULL LEFT JOIN LATERAL (SELECT coalesce(b.w, a.v, 7) k FROM z) c ON true;
-- An outer join's condition over a value handed on is that join's.
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON l.i = 2;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON l.i <> 2;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i, s.y, r.j, r.k FROM (SELECT o.id i, y FROM t) s FULL JOIN (SELECT o.x j, u.id k FROM u) r ON s.y = r.k * 2) l ON l.i = 2;
EXPLAIN (COSTS OFF) SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.i FROM (SELECT o.id i, y FROM t) s JOIN u ON true) l ON l.i IS NULL;
-- EXISTS over a value handed on: it is no column of the item it is evaluated at (a panic in checked builds).
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.k x, s.h z FROM (SELECT t.id k, o.x h FROM t) s JOIN (SELECT id x, y FROM t) b ON s.k = b.x WHERE EXISTS (SELECT 1 FROM t q WHERE q.id = s.h)) l ON true;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.h + 1 x FROM (SELECT t.id k, o.id h FROM t) s JOIN (SELECT id x, y FROM t) b ON s.k = b.x WHERE EXISTS (SELECT 1 FROM t q WHERE q.id = s.h)) l ON l.x = o.x;
