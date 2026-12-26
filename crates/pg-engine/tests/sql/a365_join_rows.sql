-- Rows of joins whose select list leaves the join's columns out, and what proves a key unique.
CREATE TABLE ja(id int PRIMARY KEY, y int);
CREATE TABLE jb(id int PRIMARY KEY, x int);
CREATE TABLE jc(id int PRIMARY KEY, w int);
CREATE TABLE jd(id int PRIMARY KEY, k int, u bigint, w int);
CREATE INDEX jd_k ON jd(k);
CREATE TABLE je(id int, w int);
INSERT INTO ja SELECT g, g FROM generate_series(1, 100) g;
INSERT INTO jb SELECT g, g FROM generate_series(1, 100) g;
INSERT INTO jc SELECT g, g * 10 FROM generate_series(1, 100) g;
INSERT INTO jd SELECT g, CASE WHEN g % 7 <> 0 THEN g * 3 % 20 END, g * 37 % 100 + 1, g * 10 FROM generate_series(1, 100) g;
INSERT INTO je SELECT g, g * 10 FROM generate_series(1, 80) g;
VACUUM ANALYZE ja;
VACUUM ANALYZE jb;
VACUUM ANALYZE jc;
VACUUM ANALYZE jd;
-- A hash join nothing reads a column of, below another join.
SELECT c.w FROM ja a JOIN jb b ON a.y = b.x LEFT JOIN jc c ON c.id = b.id WHERE b.id = 14;
SELECT count(c.w) FROM ja a JOIN jb b ON a.y = b.x LEFT JOIN jc c ON c.id = b.id WHERE b.id = 14;
SELECT c.w FROM ja a JOIN jb b ON a.y = b.x FULL JOIN jc c ON c.id = b.id WHERE b.id = 14;
SELECT c.w FROM ja a, jb b, jc c WHERE b.x = a.y AND c.id = b.id AND b.id = 14;
SELECT count(*) FROM ja a JOIN jb b ON a.y = b.x LEFT JOIN jc c ON c.id = b.id WHERE b.id = 14;
-- A filter above an outer join reads a column no index-only scan has.
SET enable_seqscan = off;
SELECT 1 FROM je r0 LEFT JOIN jd r1 ON r1.id = r0.id JOIN jb r2 ON r2.id = r0.id WHERE r0.id = 5 AND r1.w IS NULL;
SELECT 1 FROM je r0 LEFT JOIN jd r1 ON r1.id = r0.id JOIN jb r2 ON r2.id = r0.id WHERE r0.id = 5 AND r1.w IS NOT NULL;
EXPLAIN (COSTS OFF) SELECT 1 FROM je r0 LEFT JOIN jd r1 ON r1.id = r0.id JOIN jb r2 ON r2.id = r0.id WHERE r0.id = 5 AND r1.w IS NULL;
RESET enable_seqscan;
-- A semi join made below the join that reads a column of its class.
SELECT r2.w FROM ja r0 JOIN jd r1 ON r1.u = r0.y RIGHT JOIN je r2 ON r2.id = r1.k WHERE r0.id = 2 AND EXISTS (SELECT 1 FROM jb x JOIN jc y ON x.x = y.id WHERE x.id = r1.k);
-- Two columns of one relation in a class, with an outer join: its index's order is the class's.
SET enable_hashjoin = off;
SET enable_nestloop = off;
SELECT a.id FROM ja a JOIN jd d ON d.k = a.id AND d.id = a.id LEFT JOIN jc c ON c.w = a.id;
RESET enable_hashjoin;
RESET enable_nestloop;
-- A class of int and bigint columns.
SELECT count(*), max(d.w) FROM je r0 JOIN ja r1 ON r1.id = r0.id JOIN jd d ON d.id = r0.id JOIN jb r3 ON r3.x = r1.id AND r3.x = d.u;
SELECT count(*) FROM ja a, jb b, jd d WHERE a.id = b.id AND b.id = d.u AND a.id = d.id;
-- Merge joins of two keys, a NULL in the second.
SET enable_hashjoin = off;
SET enable_nestloop = off;
SELECT count(*), count(r0.w), count(r1.y) FROM jd r0 FULL JOIN (SELECT id, CASE WHEN id % 7 <> 0 THEN id * 3 % 20 END AS k, y FROM ja WHERE id > 10) r1 USING (id, k);
SELECT count(*), count(r0.w), count(r1.y) FROM jd r0 RIGHT JOIN (SELECT id, CASE WHEN id % 7 <> 0 THEN id * 3 % 20 END AS k, y FROM ja WHERE id > 10) r1 USING (id, k);
SELECT a.*, b.* FROM (VALUES (13, 1), (14, NULL), (20, 0)) a (i, j) FULL JOIN (VALUES (13, 2), (14, NULL), (20, 0)) b (i, j) ON a.i = b.i AND a.j = b.j ORDER BY 1, 3;
RESET enable_hashjoin;
RESET enable_nestloop;
-- A subquery left alone by a join that was removed, and one with a semi join.
SET enable_seqscan = off;
SELECT count(s.a) FROM (SELECT r0.w AS a, r1.id AS b FROM jd r0 JOIN jd r1 ON r1.k = r0.k AND r1.w > r0.id WHERE r0.id = 11 AND r0.id IN (SELECT x.k FROM jd x)) s LEFT JOIN jc z ON z.id = s.b;
SELECT count(s.a) FROM (SELECT r1.w AS a, r2.id AS b FROM jd r1 LEFT JOIN jd r2 ON r2.k = r1.k WHERE r1.id = 11 AND EXISTS (SELECT 1 FROM jb x WHERE x.id = r1.k)) s LEFT JOIN jc z ON z.id = s.b;
SET join_collapse_limit = 1;
SELECT count(a) FROM (SELECT r1.w AS a, r2.id AS b FROM jd r1 LEFT JOIN jd r2 ON r2.k = r1.k WHERE r1.id = 11 AND EXISTS (SELECT 1 FROM jb x WHERE x.id = r1.k)) s;
SELECT count(r3.w) FROM ja r0 JOIN ja r1 ON r1.id = r0.id JOIN jd r2 ON r2.k = r1.id JOIN ja r4 ON r4.id = r1.id JOIN jd r3 ON r3.id = r1.id WHERE NOT EXISTS (SELECT 1 FROM jb x WHERE x.id = r1.id + 90);
RESET join_collapse_limit;
RESET enable_seqscan;
-- A filter over the kept relation of a removed self-join stays above the outer join that nulls it.
SELECT count(*) FROM ja a LEFT JOIN (jd x JOIN jd y ON x.id = y.id) ON a.y = x.u WHERE y.k IS NULL;
SELECT count(*) FROM jd x JOIN jd y ON y.id = x.id FULL JOIN jb b ON b.id = x.id RIGHT JOIN ja a ON a.id = x.u WHERE y.w IS NULL;
EXPLAIN (COSTS OFF) SELECT count(*) FROM ja a LEFT JOIN (jd x JOIN jd y ON x.id = y.id) ON a.y = x.u WHERE y.k IS NULL;
-- A Memoize's key comes from the outer side of its own nested loop.
CREATE TABLE jm(id int PRIMARY KEY, k bigint, u int, v text, w int);
CREATE TABLE js(id int PRIMARY KEY, k int, u bigint, v text, w int);
CREATE INDEX js_k ON js(k);
CREATE TABLE jt(id int PRIMARY KEY, k int, w int);
INSERT INTO jm SELECT g, g * 7 % 500, g * 37 % 2500 + 1, 'v' || g % 9 || '_t4', g * 10 + 4 FROM generate_series(1, 2500) g;
INSERT INTO js SELECT g, CASE WHEN g % 7 <> 0 THEN g * 4 % 20 END, g * 37 % 100 + 1, 'v' || g % 9 || '_t1', g * 10 + 1 FROM generate_series(1, 100) g;
INSERT INTO jt SELECT g, g * 6 % 4, g * 10 + 3 FROM generate_series(1, 12) g;
VACUUM ANALYZE jm;
VACUUM ANALYZE js;
VACUUM ANALYZE jt;
SET enable_material = off;
SELECT r2.w, r1.w FROM jm r0 CROSS JOIN js r1 RIGHT JOIN jt r2 ON r2.k = r1.k WHERE r2.id = 11;
SELECT count(*), max(r1.w) FROM jt r2 JOIN jm r3 ON r3.id = r2.id LEFT JOIN (jm r0 CROSS JOIN js r1) ON r2.k = r1.k WHERE r2.id = 5;
RESET enable_material;
-- LATERAL scans whose clauses read the outer row, below a semi or anti join.
SELECT count(*), max(r2.w) FROM jd r0 JOIN ja r1 USING (id) LEFT JOIN LATERAL (SELECT id, w + r0.w AS w FROM jc x WHERE x.id = r0.u) r2 ON true WHERE r0.id = 81 AND r2.w IS NOT NULL;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT count(*), sum(r1.w) FROM je r0 LEFT JOIN LATERAL (SELECT * FROM jd x WHERE x.id = r0.id) r1 ON true LEFT JOIN je r2 ON r2.id = r1.u WHERE r2.id IS NULL;
SELECT count(*), sum(r1.w) FROM je r0 JOIN jb r2 ON r2.id = r0.id JOIN LATERAL (SELECT * FROM jd x WHERE x.id + 0 = r0.id) r1 ON true;
RESET enable_hashjoin;
RESET enable_mergejoin;
-- A deferrable key may hold duplicates until it is checked: it proves nothing.
CREATE TABLE jp(a int PRIMARY KEY DEFERRABLE INITIALLY DEFERRED, w int);
INSERT INTO jp SELECT g, g FROM generate_series(1, 50) g;
ANALYZE jp;
BEGIN;
INSERT INTO jp VALUES (1, 100), (2, 200);
SELECT count(*) FROM ja WHERE y IN (SELECT a FROM jp);
SELECT count(*) FROM ja WHERE EXISTS (SELECT 1 FROM jp WHERE jp.a = ja.y);
SELECT count(*), sum(jp.w) FROM ja JOIN jp ON jp.a = ja.y;
SELECT count(*) FROM (SELECT ja.id FROM ja LEFT JOIN jp ON jp.a = ja.y) s;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ja.id, jp.w FROM ja JOIN jp ON jp.a = ja.y;
ROLLBACK;
DROP TABLE ja, jb, jc, jd, je, jm, jp, js, jt;
