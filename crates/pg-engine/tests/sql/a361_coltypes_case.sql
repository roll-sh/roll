-- A CASE without an ELSE, and a window function, have no typmod (agent 361). The CASE: its default is a NULL constant, which has none, so the results
-- don't agree on one (select_common_typmod). roll kept the THEN results' typmod: a table made from
-- `CASE WHEN c THEN v END` over a varchar(3) refused the longer values 18.6's plain varchar takes, and a view's
-- definition read `ELSE NULL::character varying(3)`.
CREATE TABLE a361z_t (x int, v varchar(3), n numeric(4,1), c char(2));
INSERT INTO a361z_t VALUES (1, 'abc', 1.5, 'ab'), (0, 'abc', 1.5, 'ab');
CREATE TABLE a361z_c AS SELECT CASE WHEN x > 0 THEN v END AS v, CASE WHEN x > 0 THEN n END AS n, CASE x WHEN 1 THEN c END AS c, CASE WHEN x > 0 THEN v ELSE v END AS ve FROM a361z_t;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361z_c'::regclass AND attnum > 0 ORDER BY attnum;
INSERT INTO a361z_c VALUES ('abcdef', 12345.678, 'abcd', 'abc');
INSERT INTO a361z_c VALUES ('abcdef', 12345.678, 'abcd', 'abcd');
SELECT v, n, c, length(c), ve FROM a361z_c ORDER BY 1 NULLS LAST, 2;
SELECT v, CASE WHEN x > 0 THEN v END || 'z', CASE WHEN x > 0 THEN n END * 100, pg_typeof(CASE WHEN x > 0 THEN c END), length(CASE WHEN x > 0 THEN c END) FROM a361z_t ORDER BY x;
SELECT CASE WHEN x > 0 THEN c END = 'ab ', CASE WHEN x > 0 THEN c END || '|', octet_length(CASE WHEN x > 0 THEN 'a'::char(4) END) FROM a361z_t ORDER BY x;
CREATE VIEW a361z_v AS SELECT CASE WHEN x > 0 THEN v END AS v, CASE WHEN x > 0 THEN ARRAY[v] END AS va, CASE WHEN x > 0 THEN v ELSE NULL END AS vn, CASE WHEN x > 0 THEN n WHEN x < 0 THEN n END AS n FROM a361z_t;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361z_v'::regclass AND attnum > 0 ORDER BY attnum;
SELECT pg_get_viewdef('a361z_v'::regclass);
EXPLAIN (VERBOSE, COSTS OFF) SELECT CASE WHEN x > 0 THEN v END, CASE x WHEN 1 THEN n END FROM a361z_t WHERE CASE WHEN x > 0 THEN v END IS NOT NULL ORDER BY CASE WHEN x > 0 THEN c END;
-- A window function's result has none either.
CREATE TABLE a361z_w AS SELECT lag(v) OVER (ORDER BY x) AS lg, lead(n) OVER (ORDER BY x) AS ld, first_value(c) OVER (ORDER BY x) AS fv, last_value(v) OVER () AS lv, nth_value(n, 1) OVER () AS nv, max(v) OVER () AS mx, v FROM a361z_t;
SELECT attname, format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'a361z_w'::regclass AND attnum > 0 ORDER BY attnum;
SELECT lg, ld, fv, lv, nv, mx, v FROM a361z_w ORDER BY lg NULLS FIRST;
DROP TABLE a361z_t CASCADE;
DROP TABLE a361z_c, a361z_w;
-- (An ambiguous aggregate or prefix operator over a parameter of unknown type: the errors' hints.)
PREPARE a361z_p AS SELECT sum($1);
PREPARE a361z_p AS SELECT - $1;
