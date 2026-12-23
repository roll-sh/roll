-- The SQL catalog and the declarations used for planning must agree.
SELECT p.oid::regprocedure, provolatile, proparallel, proisstrict, prorettype::regtype, proretset
FROM pg_proc p
WHERE proname IN ('lower', 'date_trunc', 'age', 'timezone', 'now', 'random', 'nextval',
                  'jsonb_build_object', 'jsonb_to_recordset', 'unnest', 'array_append', 'generate_series',
                  'timestamptz_pl_interval', 'date_eq_timestamptz', 'ts_match_tt', '_pg_index_position')
ORDER BY 1;
-- Qualify a function only when its schema is outside the search path.
SET search_path = information_schema, public;
SELECT oid::regproc, oid::regprocedure FROM pg_proc WHERE proname = '_pg_index_position';
RESET search_path;
-- Index eligibility follows the overload, including the operator form.
CREATE TEMP TABLE f45 (d date, ts timestamp, z timestamptz, i interval, t text);
CREATE INDEX f45_age ON f45 ((age(z, z)));
CREATE INDEX f45_sum ON f45 ((z + i));
CREATE INDEX f45_date ON f45 ((d = z));
CREATE INDEX f45_cmp ON f45 ((timestamp_cmp_timestamptz(ts, z)));
CREATE INDEX f45_match ON f45 ((t @@ t));
CREATE INDEX f45_json ON f45 ((jsonb_build_object()));
CREATE INDEX f45_txt_int ON f45 ((t || 1));
CREATE INDEX f45_txt_zone ON f45 ((t || z));
DROP TABLE f45;
-- Unsafe even when the argument is constant.
SET debug_parallel_query = on;
EXPLAIN (COSTS OFF) SELECT information_schema._pg_index_position(123::oid, 1::smallint);
RESET debug_parallel_query;
-- The prepared plan must reflect the current zone on each execution.
SET TIME ZONE 'UTC';
PREPARE t45 AS SELECT date '2024-01-01' = timestamptz '2024-01-01 00:00+00' AS same_time,
    (timestamptz '2024-03-10 01:00+00' + interval '1 day') AT TIME ZONE 'UTC' AS next_day;
EXECUTE t45;
SET TIME ZONE 'America/New_York';
EXECUTE t45;
DEALLOCATE t45;
RESET TIME ZONE;
-- Planning can fold an immutable error before LIMIT, but not a stable one.
SELECT age(timestamptz 'infinity', timestamptz 'infinity') LIMIT 0;
SELECT pg_event_trigger_table_rewrite_oid() LIMIT 0;
SELECT jsonb_to_recordset(NULL::jsonb);
SELECT * FROM jsonb_to_recordset(NULL::jsonb) AS f(i int);
SELECT unnest(NULL::int[]);
SELECT * FROM unnest(NULL::int[], ARRAY[1, 2]);
