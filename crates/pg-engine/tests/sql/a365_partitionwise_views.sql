-- Joins of partitioned tables partition by partition: views and sub-selects among the
-- items, and partitions some of the items don't have.
CREATE SCHEMA a365_pw; SET search_path = a365_pw;
CREATE TABLE pa (k int, v int) PARTITION BY RANGE (k);
CREATE TABLE pa1 PARTITION OF pa FOR VALUES FROM (0) TO (4);
CREATE TABLE pa2 PARTITION OF pa FOR VALUES FROM (4) TO (99);
CREATE TABLE pb (k int, v int) PARTITION BY RANGE (k);
CREATE TABLE pb1 PARTITION OF pb FOR VALUES FROM (0) TO (4);
CREATE TABLE pb2 PARTITION OF pb FOR VALUES FROM (4) TO (99);
CREATE TABLE pd (k int, v int) PARTITION BY RANGE (k);
CREATE TABLE pd1 PARTITION OF pd FOR VALUES FROM (0) TO (4);
CREATE TABLE pd2 PARTITION OF pd FOR VALUES FROM (4) TO (99);
CREATE TABLE pd3 PARTITION OF pd DEFAULT;
CREATE TABLE pg (k int, v int) PARTITION BY RANGE (k);
CREATE TABLE pg1 PARTITION OF pg FOR VALUES FROM (0) TO (4);
CREATE TABLE pg2 PARTITION OF pg FOR VALUES FROM (99) TO (200);
INSERT INTO pa SELECT g, g % 3 FROM generate_series(1, 7) g;
INSERT INTO pb SELECT g, g FROM generate_series(1, 7) g;
INSERT INTO pd SELECT g, g % 4 FROM generate_series(1, 5) g;
INSERT INTO pd VALUES (NULL, 1), (100, 2);
INSERT INTO pg VALUES (1, 1), (2, 2), (3, 0), (100, 1), (150, 0);
CREATE VIEW v1 AS SELECT x.k, y.v, x.v + y.v AS w FROM pb x LEFT JOIN pa y USING (k);
CREATE VIEW v2 AS SELECT x.k, y.v, coalesce(y.v, 1) AS w FROM pb x LEFT JOIN pa y USING (k);
CREATE VIEW v3 AS SELECT x.k, y.v, 1 AS w FROM pb x JOIN pa y USING (k) WHERE x.v < 7;
CREATE TABLE z (k int);
INSERT INTO z SELECT generate_series(0, 8);
INSERT INTO z VALUES (100);
ANALYZE pa, pb, pd, pg, z;
SET enable_partitionwise_join = on;

-- A view with a computed column nobody reads, its outer join made an inner one.
SELECT count(*) FROM pb x LEFT JOIN v1 y ON x.k = y.k WHERE y.v = 0;
SELECT count(*) FROM pb x LEFT JOIN v2 y ON x.k = y.k WHERE y.v = 0;
SELECT count(*) FROM pb x LEFT JOIN v3 y ON x.k = y.k WHERE y.v = 0;
SELECT x.k, y.v FROM pb x LEFT JOIN v1 y ON x.k = y.k WHERE y.v = 0 ORDER BY 1;
SELECT x.k, y.w FROM pb x LEFT JOIN v1 y ON x.k = y.k WHERE y.v = 0 ORDER BY 1;
SELECT x.k FROM pb x LEFT JOIN v1 y ON x.k = y.k LEFT JOIN v3 u ON x.k = u.k WHERE y.v > 0 AND u.v < 2 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT x.k FROM pb x LEFT JOIN v1 y ON x.k = y.k WHERE y.v = 0;
BEGIN;
DELETE FROM z WHERE k IN (SELECT x.k FROM pb x LEFT JOIN v1 y ON x.k = y.k WHERE y.v = 0) RETURNING k;
ROLLBACK;

-- A partition of the side an outer join keeps that the other items don't have.
SELECT count(*) FROM pd t RIGHT JOIN (pd x LEFT JOIN pa y USING (k)) ON t.k = x.k;
SELECT x.k, t.k, y.k FROM pd t RIGHT JOIN (pd x LEFT JOIN pa y USING (k)) ON t.k = x.k ORDER BY 1, 2, 3;
SELECT count(*), count(y.k), count(u.k), count(t.k) FROM pd t RIGHT JOIN (pd u RIGHT JOIN (pd x LEFT JOIN pa y USING (k)) ON u.k = x.k) ON t.k = x.k;
SELECT count(*), count(y.k), count(g.k) FROM pa y RIGHT JOIN (pg g RIGHT JOIN pd x ON g.k = x.k) ON y.k = x.k;
SELECT count(*) FROM pa y RIGHT JOIN (pg g RIGHT JOIN pd x ON g.k = x.k) ON y.k = x.k WHERE y.k IS NOT NULL;
SELECT count(*) FROM pd w WHERE EXISTS (SELECT FROM pa y RIGHT JOIN pd x USING (k) WHERE x.k = w.k AND coalesce(y.v, 5) > 0);
SELECT count(*) FROM pd w WHERE NOT EXISTS (SELECT FROM pa y RIGHT JOIN pd x USING (k) WHERE x.k = w.k AND coalesce(y.v, 5) > 0);
SELECT count(*), count(x.k) FROM (SELECT * FROM pd x WHERE EXISTS (SELECT FROM pa y WHERE y.k = x.k)) x RIGHT JOIN pd w ON x.k = w.k;
BEGIN;
DELETE FROM z WHERE k IN (SELECT x.k FROM pd t RIGHT JOIN (pd x LEFT JOIN pa y USING (k)) ON t.k = x.k) RETURNING k;
ROLLBACK;

-- Items that all miss a partition the others have: no rows from it.
SELECT count(*), count(g.k) FROM pa x JOIN pb y USING (k) LEFT JOIN pg g USING (k);
SELECT count(*) FROM pg g JOIN pd x USING (k) JOIN pd y USING (k);
RESET enable_partitionwise_join;
SET client_min_messages = error; DROP SCHEMA a365_pw CASCADE;
