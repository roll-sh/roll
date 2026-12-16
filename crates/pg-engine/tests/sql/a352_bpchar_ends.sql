-- The planner's actual end of a bpchar column (get_actual_variable_range): a bound past the column's histogram reads
-- the column's least or greatest value from a btree index's end (exec::scan::column_end_by_index), as of text; the
-- estimate of a range past the statistics shows the end read. The ends differ in more than trailing spaces.
CREATE FUNCTION a352n_est(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  RETURN (j->0->'Plan'->>'Plan Rows')::numeric::int;
END $$;
CREATE TABLE a352n_c (k char(10), v int);
INSERT INTO a352n_c SELECT 'k' || lpad(g::text, 4, '0') || repeat(' ', g % 3), g FROM generate_series(1, 1000) g;
CREATE INDEX a352n_c_k ON a352n_c (k);
ANALYZE a352n_c;
-- Rows past the statistics' ends, at both ends, some with trailing spaces.
INSERT INTO a352n_c SELECT 'm' || lpad(g::text, 4, '0') || repeat(' ', g % 2), g FROM generate_series(1, 300) g;
INSERT INTO a352n_c SELECT 'a' || lpad(g::text, 4, '0') || repeat(' ', g % 2), g FROM generate_series(1, 300) g;
SELECT a352n_est($q$SELECT * FROM a352n_c WHERE k > 'k1000'$q$) AS past_max, a352n_est($q$SELECT * FROM a352n_c WHERE k < 'k0001'$q$) AS past_min;
SELECT a352n_est($q$SELECT * FROM a352n_c WHERE k > 'k0995'$q$) AS last_bin, a352n_est($q$SELECT * FROM a352n_c WHERE k < 'k0005'$q$) AS first_bin;
-- An unbounded bpchar, DESC.
CREATE TABLE a352n_b (k bpchar, v int);
INSERT INTO a352n_b SELECT 'k' || lpad(g::text, 4, '0') || repeat(' ', g % 3), g FROM generate_series(1, 1000) g;
CREATE INDEX a352n_b_k ON a352n_b (k DESC);
ANALYZE a352n_b;
INSERT INTO a352n_b SELECT 'm' || lpad(g::text, 4, '0') || '  ', g FROM generate_series(1, 300) g;
SELECT a352n_est($q$SELECT * FROM a352n_b WHERE k > 'k1000'$q$) AS past_max, a352n_est($q$SELECT * FROM a352n_b WHERE k < 'k0001'$q$) AS past_min;
-- A bpchar_pattern_ops index has no ordinary order: no end is read from it.
CREATE TABLE a352n_p (k char(10), v int);
INSERT INTO a352n_p SELECT 'k' || lpad(g::text, 4, '0'), g FROM generate_series(1, 1000) g;
CREATE INDEX a352n_p_k ON a352n_p (k bpchar_pattern_ops);
ANALYZE a352n_p;
INSERT INTO a352n_p SELECT 'm' || lpad(g::text, 4, '0'), g FROM generate_series(1, 300) g;
SELECT a352n_est($q$SELECT * FROM a352n_p WHERE k > 'k1000'$q$) AS past_max;
-- A nondeterministic ICU collation: the index's order is the collation's.
CREATE COLLATION a352n_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE a352n_i (k char(10) COLLATE a352n_ci, v int);
INSERT INTO a352n_i SELECT 'k' || lpad(g::text, 4, '0'), g FROM generate_series(1, 1000) g;
CREATE INDEX a352n_i_k ON a352n_i (k);
ANALYZE a352n_i;
INSERT INTO a352n_i SELECT 'M' || lpad(g::text, 4, '0'), g FROM generate_series(1, 300) g;
SELECT a352n_est($q$SELECT * FROM a352n_i WHERE k > 'k1000'$q$) AS past_max;
DROP TABLE a352n_c, a352n_b, a352n_p, a352n_i;
DROP COLLATION a352n_ci;
DROP FUNCTION a352n_est(text);
