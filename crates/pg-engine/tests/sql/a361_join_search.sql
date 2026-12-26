-- The join search PostgreSQL 18.6 makes (agent 361): which side of a join over a nested loop is hashed
-- (a hash clause's bucket statistics are the first hash path's over it, RestrictInfo's cache), JOIN syntax
-- and subqueries' FROM lists kept as sub-lists by join_collapse_limit / from_collapse_limit (their
-- relations still members of the query's equivalence classes; every join type but FULL), more than eight
-- items in one list, and the genetic optimizer's plans. The plans, the rows in the plan's order, EXPLAIN ANALYZE's rows and loops, and the
-- index scans counted.
-- golden: raw-order
CREATE TABLE a361_f (id int NOT NULL, k int, v text) WITH (autovacuum_enabled = off);
INSERT INTO a361_f SELECT i, i % 7000, md5((i * 3)::text) FROM generate_series(1, 21000) i;
INSERT INTO a361_f SELECT 500000 + i, 77, 'hot ' || i FROM generate_series(1, 250) i;
CREATE INDEX a361_f_k ON a361_f (k);
CREATE TABLE a361_o (k int, g int);
INSERT INTO a361_o SELECT i, i % 7 FROM generate_series(1, 400) i;
INSERT INTO a361_o VALUES (NULL, 1), (6999, 2), (7000, 3), (900000, 4);
CREATE TABLE a361_x (id int, w int);
INSERT INTO a361_x SELECT i * 3, i FROM generate_series(1, 3000) i;
VACUUM ANALYZE a361_f;
ANALYZE a361_o;
ANALYZE a361_x;
CREATE TABLE a361_a (id int PRIMARY KEY, b int, c int);
INSERT INTO a361_a SELECT i, i % 300, i % 40 FROM generate_series(1, 2000) i;
CREATE TABLE a361_b (id int PRIMARY KEY, a int, d int);
INSERT INTO a361_b SELECT i, i % 2000 + 1, i % 5000 FROM generate_series(1, 20000) i;
CREATE INDEX a361_b_a ON a361_b (a);
CREATE TABLE a361_c (id int, e int);
INSERT INTO a361_c SELECT i, i % 40 FROM generate_series(1, 300) i;
CREATE TABLE a361_d (id int, f int);
INSERT INTO a361_d SELECT i, i % 7 FROM generate_series(1, 5000) i;
CREATE TABLE a361_e (id int, g int);
INSERT INTO a361_e SELECT i, i % 3 FROM generate_series(1, 40) i;
VACUUM ANALYZE a361_a;
VACUUM ANALYZE a361_b;
ANALYZE a361_c;
ANALYZE a361_d;
ANALYZE a361_e;
SET max_parallel_workers_per_gather = 0;

-- The hash side. The class {f.k, o.k, x.id % 400}: the clause (x.id % 400) = f.k is first costed hashing
-- all of a361_f (more buckets than distinct keys: the bucket size is the most common key's frequency),
-- and the Hash over the nested loop is costed with that, not with its own 2,048 buckets.
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_memoize = off;
SET enable_bitmapscan = off;
SET enable_seqscan = off;
SELECT pg_stat_force_next_flush();
CREATE TEMP TABLE a361_s AS SELECT idx_scan, idx_tup_read, idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname = 'a361_f_k';
EXPLAIN
SELECT count(*), sum(x.w), sum(f.id) FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400;
SELECT count(*), sum(x.w), sum(f.id) FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS read, i.idx_tup_fetch - s.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i, a361_s s WHERE i.indexrelname = 'a361_f_k';

-- join_collapse_limit = 1 with a WHERE over the JOIN syntax: the written order (the Hash over the
-- nested loop); without the limit a361_x joins a361_o first through the class.
SET join_collapse_limit = 1;
EXPLAIN
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
RESET join_collapse_limit;
EXPLAIN
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
SELECT x.w, f.id, o.g FROM a361_x x JOIN (a361_o o JOIN a361_f f ON f.k = o.k) ON f.k = x.id % 400 WHERE o.k IN (50, 150, 300) AND x.w % 250 = 0;
SELECT pg_stat_force_next_flush();
SELECT i.idx_scan - s.idx_scan AS scans, i.idx_tup_read - s.idx_tup_read AS read, i.idx_tup_fetch - s.idx_tup_fetch AS fetched
FROM pg_stat_user_indexes i, a361_s s WHERE i.indexrelname = 'a361_f_k';
RESET enable_mergejoin;
RESET enable_material;
RESET enable_memoize;
RESET enable_bitmapscan;
RESET enable_seqscan;

-- A sub-list's relations are the query's: the join above it takes its clause from the class of all
-- three (b.d = e.id, not the d.id = e.id written), and its costs are the whole problem's.
SET join_collapse_limit = 1;
EXPLAIN
SELECT count(*) FROM a361_e e JOIN (a361_d d JOIN a361_b b ON b.d = d.id) ON d.id = e.id;
SELECT count(*) FROM a361_e e JOIN (a361_d d JOIN a361_b b ON b.d = d.id) ON d.id = e.id;
-- nested JOIN syntax: each level a list of two; the sub-list's join relation an outer side to a
-- parameterized index scan
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN (a361_d d JOIN (a361_a a JOIN (a361_c c JOIN a361_e e ON e.id = c.e) ON c.id = a.b) ON d.id = a.c) ON a.id = b.a WHERE e.g = 1;
SELECT count(*) FROM a361_b b JOIN (a361_d d JOIN (a361_a a JOIN (a361_c c JOIN a361_e e ON e.id = c.e) ON c.id = a.b) ON d.id = a.c) ON a.id = b.a WHERE e.g = 1;
-- outer, semi and anti joins are JOIN syntax too; a FULL JOIN's order is forced whatever the limit
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b LEFT JOIN a361_d d ON d.id = b.d JOIN a361_e e ON e.id = b.a;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b LEFT JOIN (a361_a a LEFT JOIN (a361_c c LEFT JOIN a361_e e ON e.id = c.e) ON c.id = a.b) ON a.id = b.a WHERE b.id < 100;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d WHERE EXISTS (SELECT 1 FROM a361_e e WHERE e.id = b.a);
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_a a ON a.id = b.a WHERE NOT EXISTS (SELECT 1 FROM a361_e e WHERE e.id = a.c);
-- a LEFT JOIN reduced to an inner join stays JOIN syntax
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b LEFT JOIN a361_d d ON d.id = b.d LEFT JOIN a361_e e ON e.id = b.a WHERE d.f = 1 AND e.g = 1;
SELECT count(*) FROM a361_b b LEFT JOIN a361_d d ON d.id = b.d JOIN a361_e e ON e.id = b.a;
SELECT count(*) FROM a361_b b JOIN a361_a a ON a.id = b.a WHERE NOT EXISTS (SELECT 1 FROM a361_e e WHERE e.id = a.c);
-- between 1 and the number of relations: a list of three, then the rest as written
SET join_collapse_limit = 3;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d JOIN a361_a a ON a.id = b.a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1;
SET join_collapse_limit = 4;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d JOIN a361_a a ON a.id = b.a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1;
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d JOIN a361_a a ON a.id = b.a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1;
RESET join_collapse_limit;

-- from_collapse_limit: a subquery's FROM list, or JOIN syntax among a FROM list's items, joins the
-- list above only when that stays within the limit, counting the items still to come.
SET from_collapse_limit = 2;
EXPLAIN
SELECT count(*) FROM a361_e e, (SELECT b.d, d.f FROM a361_d d, a361_b b WHERE b.d = d.id) s WHERE s.d = e.id;
SELECT count(*) FROM a361_e e, (SELECT b.d, d.f FROM a361_d d, a361_b b WHERE b.d = d.id) s WHERE s.d = e.id;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b, (SELECT a.id, c.e FROM a361_a a, a361_c c, a361_e e WHERE c.id = a.b AND e.id = c.e AND e.g = 1) s WHERE s.id = b.a;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_d d JOIN a361_b b ON b.d = d.id, a361_e e WHERE d.id = e.id;
SET from_collapse_limit = 4;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e0, (SELECT b.a, b.d FROM a361_b b, a361_d d WHERE d.id = b.d) s1, a361_a a, (SELECT c.id FROM a361_c c, a361_e e WHERE e.id = c.e) s2 WHERE s1.a = a.id AND s2.id = a.b AND e0.id = a.c;
SELECT count(*) FROM a361_e e0, (SELECT b.a, b.d FROM a361_b b, a361_d d WHERE d.id = b.d) s1, a361_a a, (SELECT c.id FROM a361_c c, a361_e e WHERE e.id = c.e) s2 WHERE s1.a = a.id AND s2.id = a.b AND e0.id = a.c;
SET from_collapse_limit = 3;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d, a361_a a JOIN a361_c c ON c.id = a.b, a361_e e WHERE a.id = b.a AND e.id = c.e AND e.g = 1;
-- a subquery written with JOIN syntax keeps it when it is pulled up: a sub-list of the query's list
-- (from_collapse_limit), and sub-lists of its own (join_collapse_limit)
SET from_collapse_limit = 2;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b, (SELECT a.id FROM a361_a a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1) s WHERE s.id = b.a;
RESET from_collapse_limit;
SET join_collapse_limit = 1;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b, (SELECT a.id FROM a361_a a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1) s, a361_d d WHERE s.id = b.a AND d.id = b.d;
SELECT count(*) FROM a361_b b, (SELECT a.id FROM a361_a a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1) s, a361_d d WHERE s.id = b.a AND d.id = b.d;
RESET join_collapse_limit;

-- nine and twelve items in one list: every order searched below geqo_threshold, and past it with geqo off
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND e3.g = 1;
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND e3.g = 1;
SET geqo = off;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3, a361_c c3, a361_d d3, a361_e e4
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND c3.e = e3.id AND d3.id = c3.id AND e4.id = d3.f AND e4.g = 1;
RESET geqo;

-- The genetic optimizer (a list of geqo_threshold items or more): PostgreSQL's tours, from its generator
-- seeded by geqo_seed, so the plan is the same every time. Twelve items; five at threshold 2 with costs
-- and with another seed; nine at geqo_effort 1; outer joins; a sub-list of three under
-- join_collapse_limit; a class's clause as its first tour made it (c.id = a.b).
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3, a361_c c3, a361_d d3, a361_e e4
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND c3.e = e3.id AND d3.id = c3.id AND e4.id = d3.f AND e4.g = 1;
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3, a361_c c3, a361_d d3, a361_e e4
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND c3.e = e3.id AND d3.id = c3.id AND e4.id = d3.f AND e4.g = 1;
SET geqo_threshold = 2;
EXPLAIN
SELECT count(*) FROM a361_b b, a361_d d, a361_a a, a361_c c, a361_e e WHERE d.id = b.d AND a.id = b.a AND c.id = a.b AND e.id = c.e AND e.g = 1;
SET geqo_seed = 0.5;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b, a361_d d, a361_a a, a361_c c, a361_e e WHERE d.id = b.d AND a.id = b.a AND c.id = a.b AND e.id = c.e AND e.g = 1;
RESET geqo_seed;
SET geqo_effort = 1;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e1, a361_c c1, a361_a a1, a361_b b1, a361_d d1, a361_e e2, a361_c c2, a361_a a2, a361_e e3
WHERE c1.e = e1.id AND a1.b = c1.id AND b1.a = a1.id AND d1.id = b1.d AND e2.id = d1.f AND c2.e = e2.id AND a2.b = c2.id AND e3.id = a2.c AND e3.g = 1;
RESET geqo_effort;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_e e LEFT JOIN a361_c c ON c.e = e.id LEFT JOIN a361_a a ON a.b = c.id LEFT JOIN a361_b b ON b.a = a.id WHERE e.g = 1;
SELECT count(*) FROM a361_e e LEFT JOIN a361_c c ON c.e = e.id LEFT JOIN a361_a a ON a.b = c.id LEFT JOIN a361_b b ON b.a = a.id WHERE e.g = 1;
SET geqo_threshold = 3;
SET join_collapse_limit = 3;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b JOIN a361_d d ON d.id = b.d JOIN a361_a a ON a.id = b.a JOIN a361_c c ON c.id = a.b JOIN a361_e e ON e.id = c.e WHERE e.g = 1;
RESET join_collapse_limit;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM a361_b b, a361_a a, a361_c c, a361_e e WHERE a.id = b.a AND c.id = a.b AND e.id = c.e AND e.g = 1;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET geqo_threshold;
