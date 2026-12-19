-- Varlena types stored plain (typstorage 'p': tsquery, int2vector, oidvector) keep their 4-byte
-- header however short the value: ANALYZE's avg_width, pg_column_size of a stored value and of
-- one computed, the table's pages and the costs over them. (A text column beside them, packed.)
CREATE TABLE a360_ps (id int, q tsquery, iv int2vector, ov oidvector, t text) WITH (autovacuum_enabled = off);
INSERT INTO a360_ps SELECT g, to_tsquery('simple', 'a' || g || ' & b'), ('1 ' || g % 7)::int2vector, ('23 ' || g)::oidvector, 'x' || g FROM generate_series(1, 2000) g;
ANALYZE a360_ps;
SELECT attname, avg_width FROM pg_stats WHERE tablename = 'a360_ps' ORDER BY attname;
SELECT relpages FROM pg_class WHERE relname = 'a360_ps';
SELECT pg_column_size(q) AS q, pg_column_size(iv) AS iv, pg_column_size(ov) AS ov, pg_column_size(t) AS t FROM a360_ps WHERE id = 7;
SELECT pg_column_size('a & b'::tsquery) AS q, pg_column_size('1 2'::int2vector) AS iv, pg_column_size('xy'::text) AS t;
EXPLAIN SELECT * FROM a360_ps;
DROP TABLE a360_ps;
