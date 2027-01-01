-- Partitions by a date or a time are left out for a date, a timestamp or a timestamptz alike, as the plan is made or as it starts.
SET TIME ZONE 'UTC';
SET DateStyle = 'ISO, MDY';
CREATE FUNCTION a364_parts(t text, ty text) RETURNS void LANGUAGE plpgsql AS $$ DECLARE i int; BEGIN
    EXECUTE format('CREATE TABLE %s (at %s, v int) PARTITION BY RANGE (at)', t, ty);
    FOR i IN 0..3 LOOP
        EXECUTE format('CREATE TABLE %s%s PARTITION OF %s FOR VALUES FROM (%L) TO (%L)', t, i, t, CURRENT_DATE - 2 + i, CURRENT_DATE - 1 + i);
        EXECUTE format('INSERT INTO %s SELECT g, %s FROM generate_series(%L::timestamp, %L::timestamp + interval ''23 hours'', ''6 hours'') g', t, i, CURRENT_DATE - 2 + i, CURRENT_DATE - 2 + i);
    END LOOP;
END $$;
SELECT a364_parts('a364_pz', 'timestamptz'), a364_parts('a364_ps', 'timestamp'), a364_parts('a364_pd', 'date');
ANALYZE a364_pz, a364_ps, a364_pd;
EXPLAIN (COSTS OFF) SELECT * FROM a364_pz WHERE at >= CURRENT_DATE;
EXPLAIN (COSTS OFF) SELECT * FROM a364_pz WHERE at >= CURRENT_DATE - 1 AND at < CURRENT_DATE;
EXPLAIN (COSTS OFF) SELECT * FROM a364_pz WHERE at BETWEEN CURRENT_DATE AND now();
EXPLAIN (COSTS OFF) SELECT * FROM a364_pz WHERE at IN (CURRENT_DATE, CURRENT_DATE - 1);
EXPLAIN (COSTS OFF) SELECT * FROM a364_ps WHERE at >= CURRENT_DATE;
EXPLAIN (COSTS OFF) SELECT * FROM a364_ps WHERE at > now();
EXPLAIN (COSTS OFF) SELECT * FROM a364_pd WHERE at >= now();
EXPLAIN (COSTS OFF) SELECT * FROM a364_pd WHERE at >= date_trunc('day', now());
EXPLAIN (COSTS OFF) SELECT * FROM a364_pd WHERE at = LOCALTIMESTAMP;
EXPLAIN (COSTS OFF) DELETE FROM a364_pz WHERE at < CURRENT_DATE - 1;
EXPLAIN (COSTS OFF) UPDATE a364_pd SET v = v + 1 WHERE at > now();
SELECT (SELECT count(*) FROM a364_pz WHERE at >= CURRENT_DATE) AS pz, (SELECT count(*) FROM a364_ps WHERE at >= CURRENT_DATE) AS ps,
    (SELECT count(*) FROM a364_pd WHERE at >= date_trunc('day', now())) AS pd, (SELECT count(*) FROM a364_pd WHERE at > now() - interval '1 day') > 0 AS pd2;
-- A constant that doesn't go by the time zone: as the plan is made.
CREATE TABLE a364_pf (at timestamp, v int) PARTITION BY RANGE (at);
CREATE TABLE a364_pf1 PARTITION OF a364_pf FOR VALUES FROM ('2026-01-01') TO ('2026-02-01');
CREATE TABLE a364_pf2 PARTITION OF a364_pf FOR VALUES FROM ('2026-02-01') TO ('2026-03-01');
CREATE TABLE a364_pf3 PARTITION OF a364_pf DEFAULT;
EXPLAIN (COSTS OFF) SELECT * FROM a364_pf WHERE at >= date '2026-02-01' AND at < date '2026-02-10';
EXPLAIN (COSTS OFF) SELECT * FROM a364_pf WHERE at < date '2026-02-01';
EXPLAIN (COSTS OFF) SELECT * FROM a364_pf WHERE at = date 'infinity';
CREATE TABLE a364_pl (d date, v int) PARTITION BY LIST (d);
CREATE TABLE a364_pl1 PARTITION OF a364_pl FOR VALUES IN ('2026-01-01');
CREATE TABLE a364_pl2 PARTITION OF a364_pl FOR VALUES IN ('2026-01-02');
CREATE TABLE a364_pl3 PARTITION OF a364_pl DEFAULT;
EXPLAIN (COSTS OFF) SELECT * FROM a364_pl WHERE d = timestamp '2026-01-02';
EXPLAIN (COSTS OFF) SELECT * FROM a364_pl WHERE d = timestamp '2026-01-02 05:00';
EXPLAIN (COSTS OFF) SELECT * FROM a364_pl WHERE d <> timestamp '2026-01-02 05:00';
EXPLAIN (COSTS OFF) SELECT * FROM a364_pl WHERE d <= timestamp '2026-01-01 05:00';
-- The partitions follow the time zone of the run.
CREATE TABLE a364_pt (at timestamptz, v int) PARTITION BY RANGE (at);
CREATE TABLE a364_pt1 PARTITION OF a364_pt FOR VALUES FROM ('2026-01-01') TO ('2026-01-02');
CREATE TABLE a364_pt2 PARTITION OF a364_pt FOR VALUES FROM ('2026-01-02') TO ('2026-01-03');
INSERT INTO a364_pt SELECT g, extract(hour FROM g) FROM generate_series(timestamptz '2026-01-01', '2026-01-02 23:00', '1 hour') g;
PREPARE a364_q(date) AS SELECT count(*), min(at), max(at) FROM a364_pt WHERE at >= $1;
SET plan_cache_mode = force_generic_plan;
EXPLAIN (COSTS OFF) EXECUTE a364_q('2026-01-02');
EXECUTE a364_q('2026-01-02');
SET TIME ZONE 'Asia/Tokyo';
EXPLAIN (COSTS OFF) EXECUTE a364_q('2026-01-02');
EXECUTE a364_q('2026-01-02');
SET TIME ZONE 'America/New_York';
EXPLAIN (COSTS OFF) EXECUTE a364_q('2026-01-02');
EXECUTE a364_q('2026-01-02');
RESET plan_cache_mode;
-- A CHECK of an inheriting table.
CREATE TABLE a364_ci (at timestamp, d date);
CREATE TABLE a364_ci1 (CHECK (at >= '2026-01-01' AND at < '2026-02-01' AND d < '2026-02-01')) INHERITS (a364_ci);
CREATE TABLE a364_ci2 (CHECK (at >= '2026-02-01' AND at < '2026-03-01' AND d >= '2026-02-01')) INHERITS (a364_ci);
EXPLAIN (COSTS OFF) SELECT * FROM a364_ci WHERE at >= date '2026-02-01';
EXPLAIN (COSTS OFF) SELECT * FROM a364_ci WHERE d < timestamp '2026-02-01 00:00';
RESET ALL;
DEALLOCATE ALL;
DROP TABLE a364_pz, a364_ps, a364_pd, a364_pf, a364_pl, a364_pt, a364_ci CASCADE;
DROP FUNCTION a364_parts(text, text);
