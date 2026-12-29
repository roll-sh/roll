-- A FROM item of one row is put into its query, and what isn't immutable there runs each time: a kept plan had the first run's setting, time and conversions.
CREATE TABLE one_row_log (a text, b timestamptz);
PREPARE o_item AS SELECT current_setting('datestyle'), x FROM (SELECT 1 x) q;
PREPARE o_values AS SELECT current_setting('datestyle') || x FROM (VALUES (' v')) q(x);
PREPARE o_where AS SELECT count(*) FROM (SELECT 1 x) q WHERE current_setting('datestyle') = 'ISO, DMY';
PREPARE o_and AS SELECT x FROM (SELECT 1 x) q WHERE x = 1 AND current_setting('datestyle') = 'ISO, DMY';
PREPARE o_agg AS SELECT max(current_setting('datestyle')), count(*) FILTER (WHERE current_setting('datestyle') = 'ISO, DMY') FROM (SELECT 1 x) q;
PREPARE o_union AS SELECT s FROM (SELECT current_setting('datestyle') s UNION ALL SELECT 'ISO, DMY') q WHERE s = 'ISO, DMY';
PREPARE o_conv AS SELECT to_date(x, 'YYYY-MM-DD')::text, x::text::date::text FROM (SELECT '2026-02-01'::text x) q;
PREPARE o_zone AS INSERT INTO one_row_log SELECT x, d::timestamptz FROM (SELECT 'z'::text x, '2026-01-01'::date d) q;
SET datestyle = 'ISO, MDY'; SET timezone = 'UTC';
EXECUTE o_item; EXECUTE o_values; EXECUTE o_where; EXECUTE o_and; EXECUTE o_agg; EXECUTE o_union; EXECUTE o_conv; EXECUTE o_zone;
SET datestyle = 'ISO, DMY'; SET timezone = 'Asia/Tokyo';
EXECUTE o_item; EXECUTE o_values; EXECUTE o_where; EXECUTE o_and; EXECUTE o_agg; EXECUTE o_union; EXECUTE o_zone;
SET datestyle = 'German, DMY';
EXECUTE o_conv; EXECUTE o_item;
SET datestyle = 'ISO, MDY'; SET timezone = 'UTC';
SELECT * FROM one_row_log ORDER BY b;
-- The time of each transaction.
PREPARE o_now AS SELECT now() = transaction_timestamp(), x FROM (VALUES (1)) q(x);
EXECUTE o_now;
SELECT pg_sleep(0.01);
EXECUTE o_now;
-- What is immutable is folded, in the parts that are.
EXPLAIN (VERBOSE, COSTS OFF) SELECT coalesce(y, now()), CASE WHEN x = 1 THEN now() ELSE '2020-01-01' END, CASE WHEN x = 2 THEN now() WHEN now() > '2020-01-01' THEN '2020-01-01' END, CASE x WHEN 1 THEN now() END FROM (SELECT 1 x, null::timestamptz y) q;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x + 1, x + 1 + extract(year FROM now()), ARRAY[x, x + 1], ARRAY[x, extract(year FROM now())::int], now() + x * interval '1 day', nullif(x, 1), greatest(x, 2), x IN (1, 2), x IS NULL FROM (SELECT 1 x) q;
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 FROM (SELECT 1 x) q WHERE x = 1 AND now() > '2020-01-01';
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 FROM (SELECT 1 x) q WHERE x = 2 AND now() > '2020-01-01';
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 FROM (SELECT 1 x) q WHERE x = 2 OR now() > '2020-01-01';
EXPLAIN (VERBOSE, COSTS OFF) SELECT max(x), max(now()), max(x + 1) FILTER (WHERE now() > '2020-01-01') FROM (SELECT 1 x) q;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT now() n) q WHERE n > '2020-01-01';
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT now() a UNION ALL SELECT '2020-01-01') q WHERE a > '2021-01-01';
EXPLAIN (VERBOSE, COSTS OFF) INSERT INTO one_row_log SELECT x, now() FROM (VALUES ('a')) q(x);
-- What fails as it is folded fails the statement, whatever a NULL, a false or a true beside it would decide after it.
SELECT 1 FROM (SELECT 1 x) q WHERE 1 / (x - 1) = 1 AND x = 2 AND now() IS NOT NULL;
SELECT 1 FROM (SELECT 1 x) q WHERE x = 2 AND 1 / (x - 1) = 1 AND now() IS NOT NULL;
SELECT 1 FROM (SELECT 1 x) q WHERE x = 1 OR 1 / (x - 1) = 1 OR now() IS NULL;
SELECT 1 FROM (SELECT 1 x) q WHERE 1 / (x - 1) = 1 OR x = 1 OR now() IS NULL;
SELECT coalesce(x::text, (1 / (x - 1))::text, now()::text), CASE WHEN x = 1 THEN 'a' WHEN 1 / (x - 1) = 1 THEN now()::text END FROM (SELECT 1 x) q;
SELECT coalesce((1 / (x - 1))::text, x::text, now()::text) FROM (SELECT 1 x) q;
SELECT now() + (NULL::int / (x - 1)) * interval '1 day' FROM (SELECT 1 x) q;
DROP TABLE one_row_log;
DEALLOCATE ALL;
