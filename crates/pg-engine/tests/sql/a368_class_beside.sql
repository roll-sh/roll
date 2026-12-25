-- Columns made equal through a third one, beside another condition between the very same two: their equality is still checked.
CREATE TABLE bt (id int, a int, b int);
INSERT INTO bt SELECT i, i % 7, i % 3 FROM generate_series(1, 50) i;
CREATE TABLE br (x int, y int);
INSERT INTO br SELECT i, i % 4 FROM generate_series(1, 20) i;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id > a WHERE x = a;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id >= a WHERE x = a;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND a <= id WHERE x = a;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id <> a WHERE x = a;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND a <> id WHERE x = a;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id = a WHERE x = a;
SELECT count(*) FROM bt RIGHT JOIN br ON x = id AND id >= a WHERE x = a;
SELECT count(*) FROM br JOIN bt ON id > a WHERE x = id AND x = a;
SELECT count(*) FROM br JOIN bt ON id >= a WHERE a = x AND id = x;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id > a WHERE x = a AND x = 3;
SELECT count(*) FROM br r1 LEFT JOIN br r2 ON r2.x >= r1.y JOIN bt ON r1.x = id AND id >= a WHERE a = r1.x AND r2.x = id;
SELECT count(*) FROM br WHERE EXISTS (SELECT 1 FROM bt WHERE id = x AND a = x AND id > a);
SELECT count(*) FROM br WHERE x IN (SELECT id FROM bt WHERE a = x AND id >= a);
SELECT count(*) FROM br WHERE NOT EXISTS (SELECT 1 FROM bt WHERE id = x AND a = x AND id > a);
EXPLAIN (COSTS OFF) SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id > a WHERE x = a;
EXPLAIN (COSTS OFF) SELECT count(*) FROM bt, br WHERE id >= a AND x = a AND x = id;
-- The same through indexes, over partitions and children, other types and a function.
CREATE INDEX ON bt (id);
CREATE INDEX ON bt (a);
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id >= a WHERE x = a;
CREATE TABLE bp (id bigint, a numeric) PARTITION BY RANGE (id);
CREATE TABLE bp1 PARTITION OF bp FOR VALUES FROM (0) TO (20);
CREATE TABLE bp2 PARTITION OF bp DEFAULT;
INSERT INTO bp SELECT i, i % 7 FROM generate_series(1, 50) i;
SELECT count(*) FROM br LEFT JOIN bp ON x = id AND id >= a WHERE x = a;
CREATE TABLE bc () INHERITS (bt);
INSERT INTO bc SELECT i, i % 5, 0 FROM generate_series(1, 9) i;
SELECT count(*) FROM br LEFT JOIN bt ON x = id AND id >= a WHERE x = a;
SELECT count(*) FROM generate_series(1, 9) g(x) LEFT JOIN bc ON x = id AND id >= a WHERE x = a;
-- A join sent to another server, its clause between the same two columns (only planned).
CREATE EXTENSION postgres_fdw;
CREATE SERVER bs FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host '127.0.0.1', port '1', dbname 'x', fdw_startup_cost '1', fdw_tuple_cost '1');
CREATE USER MAPPING FOR CURRENT_USER SERVER bs OPTIONS (user 'u', password 'x');
CREATE FOREIGN TABLE bfa (id int, a int) SERVER bs;
CREATE FOREIGN TABLE bfb (id int, a int) SERVER bs;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
CREATE FUNCTION sent(q text) RETURNS TABLE (ge bool, ne bool, eq bool) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  FOR l IN EXECUTE 'EXPLAIN (VERBOSE, COSTS OFF) ' || q LOOP
    IF l LIKE '%Remote SQL:%' THEN RETURN QUERY SELECT l LIKE '% >= %', l LIKE '% <> %', l LIKE '% = %'; END IF;
  END LOOP;
END $$;
SELECT * FROM sent('SELECT count(*) FROM bfa JOIN bfb ON bfb.id >= bfa.id AND bfa.id = bfb.id AND bfb.id <> bfa.id');
