-- Joins whose rows nothing above reads (roll's join then makes rows of no columns): count(*)
-- over chains of inner, left, full and right joins (an outer join's unmatched rows are made
-- elsewhere, so one join gives rows of both kinds), a join condition beyond the keys, semi- and
-- anti-joins, a nested loop, and a count over a join under a Gather (forced parallel: the
-- workers make the joined rows).
CREATE TABLE a360_jr_a (id int PRIMARY KEY, b int, v int, t text) WITH (autovacuum_enabled = off);
INSERT INTO a360_jr_a SELECT i, i % 700, i % 13, 'a' || (i % 50) FROM generate_series(1, 30000) i;
CREATE TABLE a360_jr_b (id int PRIMARY KEY, c int, v int) WITH (autovacuum_enabled = off);
INSERT INTO a360_jr_b SELECT i, i % 90, i % 11 FROM generate_series(0, 899) i;
CREATE TABLE a360_jr_c (id int PRIMARY KEY, w text) WITH (autovacuum_enabled = off);
INSERT INTO a360_jr_c SELECT i, 'c' || i FROM generate_series(0, 59) i;
VACUUM ANALYZE a360_jr_a;
VACUUM ANALYZE a360_jr_b;
VACUUM ANALYZE a360_jr_c;
SET max_parallel_workers_per_gather = 0;

-- inner joins
SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b JOIN a360_jr_c c ON c.id = b.c;
-- a condition beyond the keys
SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b AND a.v > b.v JOIN a360_jr_c c ON c.id = b.c;
-- left joins: unmatched outer rows (a.b 700..899 has no b; b.c 60..89 has no c)
SELECT count(*) FROM a360_jr_b b LEFT JOIN a360_jr_c c ON c.id = b.c;
SELECT count(*) FROM a360_jr_a a LEFT JOIN a360_jr_b b ON b.id = a.b + 250 LEFT JOIN a360_jr_c c ON c.id = b.c;
-- full and right joins
SELECT count(*) FROM a360_jr_b b FULL JOIN a360_jr_c c ON c.id = b.c - 40;
SELECT count(*) FROM a360_jr_a a RIGHT JOIN a360_jr_b b ON b.id = a.b JOIN a360_jr_c c ON c.id = b.c;
-- semi- and anti-joins
SELECT count(*) FROM a360_jr_b b WHERE EXISTS (SELECT 1 FROM a360_jr_a a WHERE a.b = b.id AND a.v = 3);
SELECT count(*) FROM a360_jr_b b WHERE NOT EXISTS (SELECT 1 FROM a360_jr_c c WHERE c.id = b.c);
-- a nested loop
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT count(*) FROM a360_jr_b b JOIN a360_jr_c c ON c.id = b.c JOIN a360_jr_a a ON a.id = b.id * 7;
RESET enable_hashjoin;
RESET enable_mergejoin;
-- a count with a FILTER on a constant and a constant group over a left join
SELECT count(*) FILTER (WHERE true), 1 AS k FROM a360_jr_a a LEFT JOIN a360_jr_b b ON b.id = a.b + 300 GROUP BY 2;

-- under a Gather: the workers make the joined rows
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET parallel_leader_participation = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b;
SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b;
SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b JOIN a360_jr_c c ON c.id = b.c;
SELECT count(*) FROM a360_jr_a a LEFT JOIN a360_jr_b b ON b.id = a.b + 250;
SELECT count(*) FROM a360_jr_a a JOIN a360_jr_b b ON b.id = a.b AND a.v > b.v;
RESET parallel_leader_participation;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE a360_jr_a, a360_jr_b, a360_jr_c;
