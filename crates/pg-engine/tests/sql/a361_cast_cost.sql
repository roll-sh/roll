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
