-- A BitmapOr under a nested loop's parameterized scan, costed as PostgreSQL 18.6 costs it (agent 361): each
-- arm's index path is charged 0.1 operator a row of its own rows (cost_bitmap_tree_node), and an arm whose
-- clauses read no outer value isn't parameterized: its rows are the relation's under its restriction
-- clauses alone (20,000 here: 5.00), not the parameterized scan's few. roll charged every arm the scan's rows.
CREATE TABLE a361o_t (id int PRIMARY KEY, v int, e int2) WITH (autovacuum_enabled = off);
INSERT INTO a361o_t SELECT g, CASE WHEN g % 10 < 9 THEN 3 ELSE g END, g % 7 FROM generate_series(1, 20000) g;
ANALYZE a361o_t;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT * FROM a361o_t a JOIN a361o_t b ON a.id = b.e OR a.id = 5 WHERE b.id < 3;
EXPLAIN SELECT * FROM a361o_t a JOIN a361o_t b ON a.id IN (5, 7) OR a.id = b.e WHERE b.id < 3;
EXPLAIN SELECT * FROM a361o_t a JOIN a361o_t b ON a.id IN (b.e, 5, 7) WHERE b.id < 3;
EXPLAIN SELECT * FROM a361o_t a JOIN a361o_t b ON a.id = b.e OR a.id = b.v WHERE b.id < 3;
-- With a restriction of its own the unparameterized arm's rows are what that leaves.
EXPLAIN SELECT * FROM a361o_t a JOIN a361o_t b ON a.id = b.e OR a.id = 5 WHERE b.id < 3 AND a.v = 3;
-- Not parameterized: the relation's rows for every arm.
EXPLAIN SELECT * FROM a361o_t WHERE id IN (5, 7) OR id = 9000;
SELECT count(*) FROM a361o_t a JOIN a361o_t b ON a.id IN (b.e, 5, 7) WHERE b.id < 3;
