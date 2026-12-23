-- Infinite timestamps pass through before interval zone validation.
SELECT timestamp 'infinity' AT TIME ZONE interval '1 month', timestamptz '-infinity' AT TIME ZONE interval '1 day';
SELECT timestamp '2001-01-01' AT TIME ZONE interval '1 month';
SELECT date_part('timezone', date '1900-02-28');
-- LIMIT 0 skips stable formatting, but immutable field extraction fails during planning.
SELECT extract(year FROM timetz '14:05:06-03') LIMIT 0;
SELECT date_part('day', timetz '14:05:06-03') LIMIT 0;
SELECT to_char(interval '1 month', 'IDDD') LIMIT 0;
SELECT to_char(time '24:00', 'Day') LIMIT 0;
CREATE TEMP TABLE dt44 (d date, t timetz, i interval);
INSERT INTO dt44 VALUES ('2024-01-01', '12:00+02', '2 days');
SELECT date_part('timezone', d) FROM dt44;
CREATE INDEX dt_tt ON dt44 ((extract(hour FROM t)));
CREATE INDEX dt_iv ON dt44 ((to_char(i, 'HH24:MI')));
DROP TABLE dt44;
