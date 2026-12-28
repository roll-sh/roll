-- A clause an equivalence class makes takes its place by cost: a dearer or volatile condition is asked of the rows it leaves only.
CREATE TABLE cco (id int, k int, v int);
INSERT INTO cco SELECT i, nullif(i % 7, 6), i % 3 FROM generate_series(1, 30) i;
CREATE TABLE cco_b (id int, x int);
INSERT INTO cco_b SELECT i, i % 5 FROM generate_series(1, 20) i;
ANALYZE cco, cco_b;
SET max_parallel_workers_per_gather = 0;
CREATE SEQUENCE cco_s;
-- The same equality twice.
EXPLAIN (COSTS OFF) SELECT id FROM cco WHERE v = 1 AND v = 1 AND nextval('cco_s') > 6;
SELECT id FROM cco WHERE v = 1 AND v = 1 AND nextval('cco_s') > 6 ORDER BY id;
SELECT setval('cco_s', 1, false);
SELECT id FROM cco WHERE nextval('cco_s') > 6 AND v = 1 AND v = 1 ORDER BY id;
SELECT setval('cco_s', 1, false);
-- Two columns and a constant.
EXPLAIN (COSTS OFF) SELECT id FROM cco WHERE nextval('cco_s') > 1 AND v = k AND k = 1;
SELECT id FROM cco WHERE nextval('cco_s') > 1 AND v = k AND k = 1 ORDER BY id;
SELECT setval('cco_s', 1, false);
SELECT b.id, c.id FROM cco_b b JOIN cco c ON c.k = b.x WHERE c.v = 1 AND c.v = 1 AND nextval('cco_s') > 6 ORDER BY 1, 2;
SELECT setval('cco_s', 1, false);
-- An error in a dearer condition.
CREATE FUNCTION cco_f(int) RETURNS bool LANGUAGE plpgsql AS 'BEGIN IF $1 % 3 <> 1 THEN RAISE EXCEPTION ''asked of %'', $1; END IF; RETURN true; END';
SELECT count(*) FROM cco WHERE cco_f(id) AND v = 1 AND v = 1;
-- Under a policy too: behind the policy's.
ALTER TABLE cco ENABLE ROW LEVEL SECURITY;
CREATE POLICY cco_q ON cco USING (id <> 9 AND v < 2);
CREATE ROLE cco_r;
GRANT ALL ON cco, cco_b, cco_s TO cco_r;
SET ROLE cco_r;
EXPLAIN (COSTS OFF) SELECT id FROM cco WHERE nextval('cco_s') > 6 AND v = 1 AND v = 1;
SELECT id FROM cco WHERE nextval('cco_s') > 6 AND v = 1 AND v = 1 ORDER BY id;
RESET ROLE;
SELECT setval('cco_s', 1, false);
SET ROLE cco_r;
SELECT id FROM cco WHERE v = k AND k = 1 AND nextval('cco_s') > 1 ORDER BY id;
RESET ROLE;
SELECT last_value FROM cco_s;
-- In a sub-select, with the same equality twice. (Its rows: 18.6 asks nextval once a row of cco_b that c joins, a SubPlan's; here it is asked in a join.)
SELECT setval('cco_s', 1, false);
WITH d AS (DELETE FROM cco_b b WHERE NOT EXISTS (SELECT * FROM cco c WHERE c.id = 4 AND c.k = b.x AND nextval('cco_s') > 6 AND c.id = 4) RETURNING id) SELECT count(*) FROM d;
DROP TABLE cco, cco_b;
DROP SEQUENCE cco_s;
DROP FUNCTION cco_f(int);
DROP ROLE cco_r;
