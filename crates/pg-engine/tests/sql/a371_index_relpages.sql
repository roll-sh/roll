-- relpages and reltuples of a GIN and other indexes as the table grows: VACUUM counts a GIN index's pages each time, ANALYZE every index's.
CREATE TABLE m(id int, v int[]);
INSERT INTO m SELECT g, ARRAY[g, g % 50] FROM generate_series(1, 100) g;
CREATE INDEX m_gin ON m USING gin (v);
CREATE INDEX m_hash ON m USING hash (id);
CREATE INDEX m_bt ON m (id);
SELECT relname, relpages FROM pg_class WHERE relname IN ('m_gin', 'm_bt') ORDER BY 1;
INSERT INTO m SELECT g, ARRAY[g, g % 50] FROM generate_series(101, 5000) g;
VACUUM m;
SELECT relname, relpages, reltuples FROM pg_class WHERE relname IN ('m_gin', 'm_bt') ORDER BY 1;
INSERT INTO m SELECT g, ARRAY[g, g % 50] FROM generate_series(5001, 9000) g;
VACUUM ANALYZE m;
-- (How many buckets a hash index is built with goes by an estimate of the rows, which is another here.)
SELECT relname, CASE WHEN relname <> 'm_hash' THEN relpages END, reltuples, relpages = pg_relation_size(oid) / 8192 FROM pg_class WHERE relname LIKE 'm\_%' ORDER BY 1;
DELETE FROM m WHERE id % 10 = 0;
VACUUM m;
SELECT relname, relpages, reltuples FROM pg_class WHERE relname IN ('m_gin', 'm_bt') ORDER BY 1;
CREATE TABLE b(id int, v bytea);
INSERT INTO b SELECT g, convert_to(repeat('long value ' || g, 2000), 'UTF8') FROM generate_series(1, 200) g;
CREATE INDEX b_brin ON b USING brin (v);
SELECT pg_relation_size('b_brin') / 8192;
DROP TABLE m, b;
