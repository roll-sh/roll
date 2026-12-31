-- NOT EXISTS over a join whose side has a semi join of its own: every join condition is checked.
CREATE TABLE a365ne_o(k int);
INSERT INTO a365ne_o VALUES (0), (0), (1), (4);
CREATE TABLE a365ne_l(k int, v int);
INSERT INTO a365ne_l VALUES (1,0),(2,3),(1,0),(3,0),(2,NULL),(0,1),(3,0),(6,3),(5,2),(2,3),(5,2),(6,2),(3,2),(2,NULL),(4,3),(3,1),(2,3),(5,0),(1,1),(3,1);
CREATE TABLE a365ne_m AS SELECT * FROM a365ne_l WHERE k <> 1;
ANALYZE a365ne_o, a365ne_l, a365ne_m;
CREATE VIEW a365ne_w AS SELECT k, v FROM a365ne_l x WHERE EXISTS (SELECT FROM a365ne_l y WHERE x.k = y.k);
CREATE VIEW a365ne_i AS SELECT k, v FROM a365ne_l x WHERE k IN (SELECT k FROM a365ne_l);
CREATE VIEW a365ne_n AS SELECT k, v FROM a365ne_l x WHERE NOT EXISTS (SELECT FROM a365ne_m y WHERE x.k = y.k);
EXPLAIN (COSTS OFF) SELECT count(*) FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_l a JOIN a365ne_w b ON a.k = b.k WHERE o.k = a.k AND coalesce(b.v, 5) > 3);
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_l a JOIN a365ne_w b ON a.k = b.k WHERE o.k = a.k AND coalesce(b.v, 5) > 3) ORDER BY k;
-- The view first, a comma, IN, and the outer value on the view.
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_w b JOIN a365ne_l a ON a.k = b.k WHERE o.k = a.k AND coalesce(b.v, 5) > 3) ORDER BY k;
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_w b, a365ne_l a WHERE a.k = b.k AND o.k = a.k AND b.v IS NULL) ORDER BY k;
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_l a JOIN a365ne_i b ON a.k = b.k WHERE o.k = a.k AND coalesce(b.v, 5) > 3) ORDER BY k;
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_l a JOIN a365ne_w b ON a.k = b.k WHERE o.k = b.k AND coalesce(b.v, 5) > 3) ORDER BY k;
-- Two columns, two such views, a view of an anti join.
SELECT k, v FROM a365ne_l o WHERE NOT EXISTS (SELECT FROM a365ne_m a JOIN a365ne_w b ON a.k = b.k AND a.v = b.v WHERE o.k = a.k AND o.v = a.v) ORDER BY k, v;
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_w a JOIN a365ne_i b ON a.k = b.k WHERE o.k = a.k AND b.v = 3) ORDER BY k;
SELECT k FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_n a JOIN a365ne_w b ON a.k = b.k WHERE o.k = a.k) ORDER BY k;
-- The rows a write picks.
BEGIN;
DELETE FROM a365ne_o o WHERE NOT EXISTS (SELECT FROM a365ne_l a JOIN a365ne_w b ON a.k = b.k WHERE o.k = a.k AND b.v = 3) RETURNING k;
SELECT k FROM a365ne_o ORDER BY k;
ROLLBACK;
-- A condition between two tables of the side an outer join may leave out: a row without that side meets no condition of it, and none is asked again above the join.
CREATE TABLE a365ne_p(k int, v int); INSERT INTO a365ne_p SELECT a, b FROM generate_series(0, 3) a, generate_series(0, 3) b; INSERT INTO a365ne_p VALUES (NULL, 1), (1, NULL);
CREATE TABLE a365ne_a(k int, v int); INSERT INTO a365ne_a VALUES (1, 1), (2, 2), (7, 7), (NULL, 3); CREATE TABLE a365ne_b(k int, v int); INSERT INTO a365ne_b VALUES (1, 1), (2, 3), (4, 4), (NULL, 2); CREATE TABLE a365ne_c(k int, v int); INSERT INTO a365ne_c VALUES (1, 1), (2, 2), (3, 4), (4, 1), (NULL, 5);
CREATE VIEW a365ne_wa AS SELECT k, v FROM a365ne_a x WHERE EXISTS (SELECT FROM a365ne_a y WHERE x.k = y.k); ANALYZE a365ne_p, a365ne_a, a365ne_b, a365ne_c;
SELECT k, v FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM a365ne_wa a LEFT JOIN (a365ne_b b JOIN a365ne_c c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v) ORDER BY 1, 2;
SELECT k, v FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM (a365ne_b b JOIN a365ne_c c ON coalesce(b.k, 1) = coalesce(c.k, 2)) RIGHT JOIN a365ne_wa a ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v) ORDER BY 1, 2;
SELECT k, v FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM (a365ne_a a LEFT JOIN (a365ne_b b JOIN a365ne_c c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k) JOIN a365ne_p d ON d.k = a.v AND d.v = 1 WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v) ORDER BY 1, 2;
SELECT k, v FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM a365ne_wa a FULL JOIN (a365ne_b b JOIN a365ne_c c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v) ORDER BY 1, 2;
SELECT k, v FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM a365ne_wa a LEFT JOIN (a365ne_b b JOIN a365ne_c c ON b.k = c.k) ON a.k = b.k WHERE b.k = o.k AND c.k = o.v) ORDER BY 1, 2;
BEGIN; DELETE FROM a365ne_p o WHERE NOT EXISTS (SELECT FROM a365ne_wa a LEFT JOIN (a365ne_b b JOIN a365ne_c c ON coalesce(b.k, 1) = coalesce(c.k, 2)) ON a.k = b.k WHERE coalesce(b.k, 1) = o.k AND coalesce(c.k, 2) = o.v); SELECT * FROM a365ne_p ORDER BY 1, 2; ROLLBACK;
DROP VIEW a365ne_wa; DROP TABLE a365ne_p, a365ne_a, a365ne_b, a365ne_c;
DROP VIEW a365ne_w, a365ne_i, a365ne_n;
DROP TABLE a365ne_o, a365ne_l, a365ne_m;
