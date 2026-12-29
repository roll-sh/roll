-- A sub-select in a filter is in the cost of whatever scan checks it, as in 18.6: hashed once, run again for each row, or its kept rows read again.
CREATE TABLE a365sc_a(k int, v int);
CREATE TABLE a365sc_b(k int, v int);
INSERT INTO a365sc_a SELECT g, g % 5 FROM generate_series(1, 2000) g;
INSERT INTO a365sc_b SELECT g, g % 3 FROM generate_series(1, 300) g;
ANALYZE a365sc_a, a365sc_b;
-- A WITH: alone, in a join, with a correlated sub-select, with an InitPlan.
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM a365sc_a) SELECT * FROM w WHERE k NOT IN (SELECT v FROM a365sc_b);
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM a365sc_a) SELECT * FROM w JOIN a365sc_b y ON y.k = w.k WHERE w.k NOT IN (SELECT v FROM a365sc_b);
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM a365sc_a) SELECT * FROM w JOIN a365sc_b y ON y.k = w.k WHERE w.v > (SELECT count(*) FROM a365sc_b z WHERE z.k = w.k);
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM a365sc_a) SELECT * FROM w JOIN a365sc_b y ON y.k = w.k WHERE w.v > (SELECT count(*) FROM a365sc_b z);
-- A table, a function, VALUES, a sub-select that stays one.
EXPLAIN SELECT * FROM a365sc_a w JOIN a365sc_b y ON y.k = w.k WHERE w.k NOT IN (SELECT v FROM a365sc_b);
EXPLAIN SELECT * FROM generate_series(1, 2000) w(k) JOIN a365sc_b y ON y.k = w.k WHERE w.k NOT IN (SELECT v FROM a365sc_b);
EXPLAIN SELECT * FROM (VALUES (1), (2), (3), (4)) w(k) JOIN a365sc_b y ON y.k = w.k WHERE w.k NOT IN (SELECT v FROM a365sc_b);
EXPLAIN SELECT * FROM (SELECT * FROM a365sc_a OFFSET 0) w JOIN a365sc_b y ON y.k = w.k WHERE w.k NOT IN (SELECT v FROM a365sc_b);
-- What can't be hashed is tested against the kept rows for each row.
EXPLAIN SELECT k FROM a365sc_a x WHERE v <> ALL (SELECT v FROM a365sc_b WHERE v < 1);
EXPLAIN SELECT k FROM a365sc_a x WHERE v < ANY (SELECT v FROM a365sc_b);
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM a365sc_a) SELECT k FROM w WHERE v <> ALL (SELECT v FROM a365sc_b);
-- A join chosen by it: the scan with the sub-select is the dear side.
EXPLAIN SELECT x.k, x.v FROM (SELECT * FROM a365sc_a OFFSET 0) x JOIN a365sc_a y ON y.k = x.k WHERE x.v >= (SELECT max(v) FROM a365sc_b z WHERE z.k = x.k);
DROP TABLE a365sc_a, a365sc_b;
