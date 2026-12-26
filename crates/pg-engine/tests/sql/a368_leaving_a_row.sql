-- A condition over a value of the row outside that an inner side of an inner side hands on, read by the join above both (review of cand/a368-11).
CREATE TABLE o (id int PRIMARY KEY, x int, y int);
INSERT INTO o VALUES (1, 1, 5), (2, 2, 2), (3, 1, 3), (4, 2, 4);
CREATE TABLE t (id int PRIMARY KEY, x int, y int);
INSERT INTO t VALUES (1, 1, 1), (2, 2, 3), (3, 4, 5);
CREATE INDEX ON t (id, x);
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h x FROM (SELECT a.id, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE s.k > 0) l ON l.x = o.y;
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h + 1 x FROM (SELECT a.id, a.id k, o.y h FROM o a) s JOIN t b ON s.k = b.x WHERE s.k > 0) l ON l.x > o.y;
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h x FROM (SELECT a.id, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE s.k > 0 OFFSET 0) l ON l.x = o.y;
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h x FROM (SELECT a.id, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE EXISTS (SELECT s.h)) l ON l.x = o.y;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.h x, b.x bx FROM (SELECT a.id, a.x, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE (SELECT s.h) IS NOT NULL) l ON l.x <> o.y;
SET enable_hashjoin = off; SET enable_mergejoin = off;
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h x FROM (SELECT a.id, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE s.k > 0) l ON l.x = o.y;
SELECT o.id, l.* FROM o JOIN LATERAL (SELECT s.h + 1 x FROM (SELECT a.id, a.id k, o.y h FROM o a) s JOIN t b ON s.k = b.x WHERE s.k > 0) l ON l.x > o.y;
SELECT o.id, l.* FROM o LEFT JOIN LATERAL (SELECT s.h x, b.x bx FROM (SELECT a.id, a.x, a.id k, o.id h FROM o a) s JOIN t b ON s.k = b.x WHERE (SELECT s.h) IS NOT NULL) l ON l.x <> o.y;
