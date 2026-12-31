-- ANALYZE's correlation is with the rows' places in the heap: an UPDATE moves rows to the end, and so does an INSERT into the space a VACUUM freed.
CREATE TABLE a368_co (a int, b text) WITH (autovacuum_enabled = off);
INSERT INTO a368_co SELECT g, 'a' FROM generate_series(1, 5000) g;
ANALYZE a368_co;
SELECT attname, correlation FROM pg_stats WHERE tablename = 'a368_co' ORDER BY 1;
UPDATE a368_co SET b = 'b' WHERE a % 2 = 0;
ANALYZE a368_co;
SELECT attname, correlation FROM pg_stats WHERE tablename = 'a368_co' ORDER BY 1;
DELETE FROM a368_co WHERE a % 4 = 1;
VACUUM a368_co;
INSERT INTO a368_co SELECT g, 'c' FROM generate_series(5001, 6000) g;
ANALYZE a368_co;
SELECT attname, correlation FROM pg_stats WHERE tablename = 'a368_co' ORDER BY 1;
-- What an index scan costs follows.
CREATE INDEX ON a368_co (a);
SET enable_seqscan = off; SET enable_bitmapscan = off;
EXPLAIN SELECT * FROM a368_co WHERE a BETWEEN 100 AND 900;
DROP TABLE a368_co;
