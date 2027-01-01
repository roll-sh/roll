-- 'now', 'today' and the like are read by the transaction's start wherever a text becomes a date: what COPY brings, a value cast
-- as the statement runs, a record made of json, a PL/pgSQL assignment. (A parameter's: tests/kept_plans.rs.)
CREATE DOMAIN a364_d AS timestamptz CHECK (VALUE > '2020-01-01');
CREATE TYPE a364_c AS (at timestamptz, d date);
CREATE TABLE a364_w (k int, at timestamptz, ts timestamp, d date, t time, tz timetz, a date[], r daterange, dom a364_d, c a364_c);
CREATE FUNCTION a364_right() RETURNS TABLE (k int, at boolean, ts boolean, d int, t boolean, tz boolean, a int[], r int[], dom boolean, c int) LANGUAGE sql AS $$
    SELECT k, at = now(), ts = localtimestamp, d - current_date, t = localtime, tz = current_time, ARRAY[a[1] - current_date, a[2] - current_date],
        ARRAY[lower(r) - current_date, upper(r) - current_date], dom = now(), (c).d - current_date FROM a364_w ORDER BY k $$;
BEGIN;
COPY a364_w FROM STDIN;
1	now	now	today	now	now	{yesterday,tomorrow}	[today,tomorrow)	now	(now,today)
2	 NOW 	Now	tomorrow	now	NOW	{today,now}	[yesterday,today]	now	(now,yesterday)
\.
COPY a364_w FROM STDIN (FORMAT csv);
3,now,now,yesterday,now,now,"{today,tomorrow}","[today,tomorrow]",now,"(now,tomorrow)"
\.
COPY a364_w (k, at, d) FROM STDIN WHERE at > '2020-01-01' AND d >= current_date;
4	now	today
5	now	yesterday
\.
SELECT * FROM a364_right();
TRUNCATE a364_w;
CREATE TABLE a364_s (w text, j jsonb);
INSERT INTO a364_s VALUES ('now', '{"at": "now", "d": "tomorrow"}');
INSERT INTO a364_w (k, at, ts, d, t, tz) SELECT 6, w::timestamptz, w::timestamp, w::date, w::time, w::timetz FROM a364_s;
INSERT INTO a364_w (k, c) SELECT 7, jsonb_populate_record(NULL::a364_c, j) FROM a364_s;
INSERT INTO a364_w (k, at, d) SELECT 8, x.at, x.d FROM a364_s, jsonb_to_record(j) x(at timestamptz, d date);
DO $$DECLARE at timestamptz; d date; w text := 'now'; BEGIN at := w; d := 'to' || 'day'; INSERT INTO a364_w (k, at, d) VALUES (9, at, d); EXECUTE 'INSERT INTO a364_w (k, at, d) VALUES (10, $1, $2)' USING 'now'::text::timestamptz, 'yesterday'::text::date; END$$;
SELECT * FROM a364_right();
SELECT count(*) FROM a364_w WHERE at < '2001-01-01' OR d < '2001-01-01';
ROLLBACK;
DROP FUNCTION a364_right();
DROP TABLE a364_w;
DROP TYPE a364_c;
DROP DOMAIN a364_d;
