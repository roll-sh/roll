-- Agent 360: a Parallel Hash Join in batches (hash_mem short of the inner side): inner, left and full
-- joins, keys of the outer side NULL, inner tuples of one column and of text, the leader taking part or
-- not, one batch, one batch whose buckets grew; the joins' results and the Hash's Buckets / Batches /
-- Memory Usage under EXPLAIN ANALYZE. Recorded from PostgreSQL 18.6. A Parallel Hash's Memory Usage is
-- its largest batch's 32 kB chunks and the bucket array, each participant filling chunks of its own, so
-- the same query prints one chunk or two more or fewer from run to run as the participants happen to
-- share the tuples (eight runs of each on 18.6). Each is shown as the range it falls in: the largest
-- batch's tuples packed in chunks, to a chunk more for each participant but one. (Only the Hash's line:
-- on tables this small the processes that take part in a scan vary from run to run too.)
CREATE TABLE a360_phj_in (id int, v int, t text, pad text);
INSERT INTO a360_phj_in SELECT i, i % 1000, 'value ' || i, repeat('p', 40) FROM generate_series(1, 60000) i;
CREATE TABLE a360_phj_out (id int, w int, pad text);
INSERT INTO a360_phj_out SELECT (i * 7) % 65000, i, repeat('q', 30) FROM generate_series(1, 90000) i;
INSERT INTO a360_phj_out SELECT NULL, -i, 'null key' FROM generate_series(1, 20) i;
ANALYZE a360_phj_in;
ANALYZE a360_phj_out;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET enable_mergejoin = off;
SET enable_nestloop = off;
CREATE FUNCTION a360_phj_hash(q text, lo int, hi int) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE ln text; kb int;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
    CONTINUE WHEN ln !~ 'Buckets';
    kb := substring(ln from 'Memory Usage: (\d+)kB')::int;
    IF kb BETWEEN lo AND hi THEN
      ln := regexp_replace(ln, 'Memory Usage: \d+kB', 'Memory Usage: ' || lo || '..' || hi || 'kB');
    ELSE
      ln := ln || ' (not in ' || lo || '..' || hi || ')';
    END IF;
    RETURN NEXT btrim(ln);
  END LOOP;
END $$;
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id;
SELECT a360_phj_hash('SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id', 224, 288);
SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id;
EXPLAIN (COSTS OFF) SELECT count(*), count(i.id), sum(o.w) FROM a360_phj_out o LEFT JOIN a360_phj_in i ON o.id = i.id;
SELECT a360_phj_hash('SELECT count(*), count(i.id), sum(o.w) FROM a360_phj_out o LEFT JOIN a360_phj_in i ON o.id = i.id', 224, 288);
SELECT count(*), count(i.id), sum(o.w) FROM a360_phj_out o LEFT JOIN a360_phj_in i ON o.id = i.id;
EXPLAIN (COSTS OFF) SELECT count(*), count(o.id), count(i.id) FROM a360_phj_out o FULL JOIN a360_phj_in i ON o.id = i.id;
SELECT a360_phj_hash('SELECT count(*), count(o.id), count(i.id) FROM a360_phj_out o FULL JOIN a360_phj_in i ON o.id = i.id', 224, 288);
SELECT count(*), count(o.id), count(i.id) FROM a360_phj_out o FULL JOIN a360_phj_in i ON o.id = i.id;
SET work_mem = '256kB';
SELECT a360_phj_hash('SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id', 448, 512);
SELECT a360_phj_hash('SELECT count(*), sum(o.w + length(i.t)) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id', 512, 576);
SELECT count(*), sum(o.w + length(i.t)) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id;
SELECT a360_phj_hash('SELECT count(*), sum(o.w + length(i.pad)) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id WHERE i.v < 500', 384, 448);
SELECT count(*), sum(o.w + length(i.pad)) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id WHERE i.v < 500;
SET parallel_leader_participation = off;
SELECT a360_phj_hash('SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id', 448, 480);
RESET parallel_leader_participation;
SET work_mem = '1MB';
SELECT a360_phj_hash('SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id', 2880, 2944);
SELECT a360_phj_hash('SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id WHERE i.id % 4 = 0', 856, 920);
SELECT count(*), sum(o.w) FROM a360_phj_out o JOIN a360_phj_in i ON o.id = i.id WHERE i.id % 4 = 0;
