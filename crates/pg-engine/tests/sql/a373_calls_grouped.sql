-- Groupings over set-returning select lists: the columns a call among another's arguments reads, a sub-select's own rows
CREATE TABLE d (id int PRIMARY KEY, tags int[], c text, k int);
INSERT INTO d SELECT i, ARRAY[i % 7, i % 11, i % 3 + 20], 'c' || i, i % 40 FROM generate_series(1, 20000) i;
CREATE TABLE s (id int PRIMARY KEY, tags int[], c text, k int);
INSERT INTO s SELECT * FROM d WHERE id <= 150;
CREATE TABLE e (id int, c text);
CREATE FUNCTION s7(int) RETURNS SETOF int LANGUAGE plpgsql STABLE ROWS 7 AS 'BEGIN RETURN QUERY SELECT generate_series(1, 7); END';
ANALYZE;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE FUNCTION est(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$DECLARE l text; BEGIN
  FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
    IF l ~ 'rows=' THEN RETURN NEXT regexp_replace(l, 'cost=[0-9.]+ (rows=\d+) width=\d+', '\1'); ELSE RETURN NEXT l; END IF;
  END LOOP; END$$;
-- Hashed: the table holds the columns the grouping reads, not the whole input row
SELECT est($$SELECT k, regexp_split_to_table(c, '') t FROM d GROUP BY 1, 2$$);
SELECT est($$SELECT generate_series(1, (random() * 3)::int) g, count(*) FROM d GROUP BY 1$$);
SELECT est($$SELECT unnest(tags) t, count(*) FROM d GROUP BY 1$$);
-- An array column's average number of elements
SELECT est($$SELECT id, unnest(tags) t FROM d EXCEPT SELECT id, k FROM s$$);
SELECT est($$SELECT DISTINCT k, unnest(tags) FROM d$$);
-- Grouped above the sub-select: by its rows, not the table's
SELECT est($$SELECT x.id, count(*) FROM (SELECT id, s7(1) z FROM s WHERE k < 9) x GROUP BY x.id$$);
SELECT est($$SELECT x.k, count(*) FROM (SELECT k, s7(1) z FROM s WHERE k < 9) x GROUP BY x.k$$);
SELECT est($$SELECT x.id, count(*) FROM (SELECT id, k FROM s WHERE k < 9 OFFSET 0) x GROUP BY x.id$$);
SELECT est($$SELECT x.id, count(*) FROM (SELECT id, k FROM s WHERE k < 9 OFFSET 0) x WHERE x.k = 3 GROUP BY x.id$$);
SELECT est($$WITH x AS MATERIALIZED (SELECT id, s7(1) z, k FROM s WHERE k < 9) SELECT x.id, count(*) FROM x WHERE x.k > 2 GROUP BY x.id$$);
-- A call among another's arguments
SELECT est($$SELECT generate_series(1, s7(k)) g, k + 1 FROM s INTERSECT SELECT k, id FROM d$$);
SELECT est($$SELECT DISTINCT generate_series(1, s7(k)) g FROM s$$);
-- A UNION's arms sorted and its own Sort, disabled
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT id, c FROM s WHERE id = 5 UNION SELECT id, c FROM e ORDER BY c, id;
EXPLAIN (COSTS OFF) SELECT id, c FROM s WHERE id = 5 UNION SELECT id, c FROM e ORDER BY id, c;
EXPLAIN (COSTS OFF) SELECT id, c FROM s WHERE id = 5 UNION SELECT id, c FROM e ORDER BY id DESC;
RESET enable_sort;
-- Beside a call: a call returning a row, another expression, a boolean, a volatile one, a window's result
CREATE FUNCTION s2(int) RETURNS TABLE (a int, b text) LANGUAGE plpgsql STABLE ROWS 5 AS 'BEGIN RETURN QUERY SELECT i, i::text FROM generate_series(1, 5) i; END';
SELECT est($$SELECT DISTINCT s2(k), s7(1) FROM s$$);
SELECT est($$SELECT DISTINCT s7(k), k + 1, k > 3 FROM s$$);
SELECT est($$SELECT DISTINCT s7(1), random() FROM s$$);
SELECT est($$SELECT DISTINCT s7(1), count(*) OVER () FROM s$$);
SELECT est($$SELECT DISTINCT count(*) OVER () FROM s$$);
SELECT est($$SELECT DISTINCT row_number() OVER () + k FROM s$$);
SELECT est($$SELECT DISTINCT sum(k) FILTER (WHERE id > 3) OVER (PARTITION BY c) FROM s$$);
