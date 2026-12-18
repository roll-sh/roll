-- Stored widths of extension types as PostgreSQL lays them out: hstore (count word, two HEntry
-- words a pair, keys and values), cube (the NDBOX), citext (its text), ltree (numlevel padded
-- to 8, each level's length and name MAXALIGNed): ANALYZE's avg_width, pg_column_size, pages.
CREATE EXTENSION IF NOT EXISTS hstore;
CREATE EXTENSION IF NOT EXISTS cube;
CREATE EXTENSION IF NOT EXISTS citext;
CREATE EXTENSION IF NOT EXISTS ltree;
CREATE TABLE a360_ew (id int, h hstore, c cube, ct citext, l ltree) WITH (autovacuum_enabled = off);
INSERT INTO a360_ew SELECT g, hstore(ARRAY['k' || g, 'v'], ARRAY['x' || g, NULL]), cube(ARRAY[g, g + 1], ARRAY[g + 2, g + 3]), 'Name' || g, ('top.n' || g || '.leaf')::ltree FROM generate_series(1, 1000) g;
ANALYZE a360_ew;
SELECT attname, avg_width FROM pg_stats WHERE tablename = 'a360_ew' ORDER BY attname;
SELECT relpages FROM pg_class WHERE relname = 'a360_ew';
SELECT pg_column_size(h) AS h, pg_column_size(c) AS c, pg_column_size(ct) AS ct, pg_column_size(l) AS l FROM a360_ew WHERE id = 7;
EXPLAIN SELECT * FROM a360_ew;
DROP TABLE a360_ew;
DROP EXTENSION ltree;
DROP EXTENSION citext;
DROP EXTENSION cube;
DROP EXTENSION hstore;
