-- A cast to a type with a modifier runs the type's length coercion after its conversion (agent 361):
-- cost_qual_eval charges it (text to varchar(n) is a relabeling and the coercion: one operator a row; a
-- conversion by a function or by I/O is that and the coercion), its value is no longer the column's (no
-- statistics of the column's for it), and a value known to fit pays nothing (varchar_support,
-- numeric_support, TemporalSimplify).
CREATE TABLE a361v_c (id int, t text, v8 varchar(8), v40 varchar(40), vv varchar, c char(10));
INSERT INTO a361v_c SELECT i, md5(i::text), left(md5(i::text), 8), md5(i::text), md5(i::text), left(md5(i::text), 10) FROM generate_series(1, 5000) i;
CREATE TABLE a361v_t (id int, t text, n numeric, n2 numeric(12,4), f float8, ts timestamp, ts3 timestamp(3), tz timestamptz, d date, iv interval, b bit(8), vb varbit, tm time);
INSERT INTO a361v_t SELECT i, i::text, i, i, i, timestamp '2026-01-01' + i * interval '1 min', timestamp '2026-01-01' + i * interval '1 min', timestamptz '2026-01-01 00:00+00' + i * interval '1 min', date '2026-01-01' + i % 300, '1 day', B'10101010', B'101', '10:00' FROM generate_series(1, 5000) i;
ANALYZE a361v_c;
ANALYZE a361v_t;
SET max_parallel_workers_per_gather = 0;
EXPLAIN SELECT t::varchar(10) FROM a361v_c;
EXPLAIN SELECT t::varchar FROM a361v_c;
EXPLAIN SELECT v8::varchar(10) FROM a361v_c;
EXPLAIN SELECT v40::varchar(10) FROM a361v_c;
EXPLAIN SELECT v40::varchar(40) FROM a361v_c;
EXPLAIN SELECT vv::varchar(10) FROM a361v_c;
EXPLAIN SELECT v8::text FROM a361v_c;
EXPLAIN SELECT c::varchar(10) FROM a361v_c;
EXPLAIN SELECT t::char(10) FROM a361v_c;
EXPLAIN SELECT id::char(10) FROM a361v_c;
EXPLAIN SELECT id::varchar(10) FROM a361v_c;
EXPLAIN SELECT (t || 'x')::varchar(10) FROM a361v_c;
EXPLAIN SELECT id FROM a361v_c WHERE t::varchar(10) = 'abc';
EXPLAIN SELECT id, max(t::varchar(10)) FROM a361v_c GROUP BY id;
EXPLAIN SELECT id FROM a361v_c ORDER BY t::varchar(10);
EXPLAIN SELECT id::numeric(10,2) FROM a361v_t;
EXPLAIN SELECT id::numeric FROM a361v_t;
EXPLAIN SELECT n::numeric(10,2) FROM a361v_t;
EXPLAIN SELECT n2::numeric(14,4) FROM a361v_t;
EXPLAIN SELECT n2::numeric(10,2) FROM a361v_t;
EXPLAIN SELECT f::numeric(10,2) FROM a361v_t;
EXPLAIN SELECT t::numeric(10,2) FROM a361v_t;
EXPLAIN SELECT ts::timestamp(3) FROM a361v_t;
EXPLAIN SELECT ts::timestamp(6) FROM a361v_t;
EXPLAIN SELECT ts3::timestamp(4) FROM a361v_t;
EXPLAIN SELECT ts3::timestamp(2) FROM a361v_t;
EXPLAIN SELECT ts::timestamptz(3) FROM a361v_t;
EXPLAIN SELECT d::timestamp(3) FROM a361v_t;
EXPLAIN SELECT t::timestamp(3) FROM a361v_t;
EXPLAIN SELECT iv::interval(3) FROM a361v_t;
EXPLAIN SELECT tm::time(2) FROM a361v_t;
EXPLAIN SELECT b::bit(4) FROM a361v_t;
EXPLAIN SELECT b::varbit(4) FROM a361v_t;
EXPLAIN SELECT vb::varbit(8) FROM a361v_t;
EXPLAIN SELECT id::bit(4) FROM a361v_t;
EXPLAIN SELECT f::varchar(10) FROM a361v_t;
DROP TABLE a361v_c, a361v_t;
-- Stacked casts that leave the value as it is are one relabeling, or none (eval_const_expressions: stacked
-- RelabelTypes collapse into the top one, applyRelabelType), also where the inner one is a length coercion a
-- support function removed; a length coercion over a relabeled value runs over the inner value.
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::varchar(10)::text FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::varchar(10)::varchar(20) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::varchar(10)::varchar(9) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::varchar(10)::varchar(4) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::varchar::varchar(8) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::text::varchar(8) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::text::varchar(10) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT v8::text::char(10) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t::varchar::text FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t::varchar::varchar(10) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT vv::text::varchar FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT vv::text::varchar(10) FROM a361v_c;
EXPLAIN (VERBOSE, COSTS OFF) SELECT n2::numeric(14,4)::numeric FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT n2::numeric(14,4)::numeric(16,4) FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT n2::numeric::numeric(12,4) FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ts3::timestamp(6)::timestamp FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id::oid::regclass FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id::oid::regclass::oid FROM a361v_t;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id::oid::int4 FROM a361v_t;
EXPLAIN SELECT id FROM a361v_c WHERE v8::varchar(10) = 'abc';
EXPLAIN SELECT id FROM a361v_c WHERE v8::varchar(10)::varchar(20) = 'abc';
EXPLAIN SELECT id FROM a361v_c WHERE v8::varchar(10) = vv;
EXPLAIN SELECT id FROM a361v_c WHERE v8::varchar(10) = v40::varchar(50);
EXPLAIN SELECT id FROM a361v_c WHERE t::varchar = 'abc';
EXPLAIN SELECT id FROM a361v_c WHERE vv::text::varchar::text = 'abc';
EXPLAIN SELECT id FROM a361v_c WHERE v8::text::varchar(10) = 'abc';
EXPLAIN SELECT id FROM a361v_t WHERE n2::numeric(14,4)::numeric = 5;
EXPLAIN SELECT id FROM a361v_t WHERE id::oid::regclass = 'pg_class'::regclass;
EXPLAIN SELECT count(*) FROM a361v_c a JOIN a361v_c b ON a.t::varchar(10) = b.v8::varchar(10);
EXPLAIN SELECT count(*) FROM a361v_c a JOIN a361v_c b ON a.v8::varchar(10) = b.v8::varchar(10);
EXPLAIN SELECT count(*) FROM a361v_c a JOIN a361v_c b ON a.v8::varchar(10) = b.v40;
EXPLAIN SELECT v8::varchar(10), count(*) FROM a361v_c GROUP BY v8::varchar(10);
EXPLAIN SELECT DISTINCT v8::varchar(10)::text FROM a361v_c;
SELECT v8::varchar(10)::text, v8::text::varchar(4), t::varchar::text = t, vv::text::varchar(3), id::oid::regclass::oid FROM a361v_c WHERE id <= 3 ORDER BY id;
SELECT count(*) FROM a361v_c a JOIN a361v_c b ON a.t::varchar(8) = b.v8::varchar(10);
