-- An UPDATE is HOT only when every indexed column keeps the same datum (heap_update's
-- HeapDetermineColumnsInfo, datumIsEqual: the stored image), not merely an equal value:
-- numeric 1.0 and 1.0000, or float 0 and -0, compare equal but differ as datums. A non-HOT
-- update gets a new index entry under its new TID, so the equal keys' run reads it last
-- (PostgreSQL 18.6). Found by agent 352. (The runs are read as one value: the harness sorts an
-- unordered result's rows.)

CREATE TABLE a351h_n (id int, n numeric) WITH (autovacuum_enabled = off);
CREATE INDEX a351h_n_n ON a351h_n (n);
INSERT INTO a351h_n VALUES (1, 1.0), (2, 1.00), (3, 1.000);
UPDATE a351h_n SET n = 1.0000 WHERE n::text = '1.0';
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT string_agg(id || '=' || n::text, ' ') FROM (SELECT id, n FROM a351h_n WHERE n = 1) s;
-- The same value written again (the same datum): HOT, its index entry kept.
UPDATE a351h_n SET n = 1.00 WHERE id = 2;
SELECT string_agg(id || '=' || n::text, ' ') FROM (SELECT id, n FROM a351h_n WHERE n = 1) s;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT ctid, id, n::text FROM a351h_n ORDER BY id;

CREATE TABLE a351h_f (id int, f float8) WITH (autovacuum_enabled = off);
CREATE INDEX a351h_f_f ON a351h_f (f);
INSERT INTO a351h_f VALUES (1, 0), (2, 0), (3, 0);
UPDATE a351h_f SET f = '-0' WHERE id = 1;
UPDATE a351h_f SET f = 0 WHERE id = 2;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT string_agg(id || '=' || f::text, ' ') FROM (SELECT id, f FROM a351h_f WHERE f = 0) s;
RESET enable_seqscan;
RESET enable_bitmapscan;

SELECT pg_stat_force_next_flush();
SELECT relname, n_tup_upd, n_tup_hot_upd FROM pg_stat_user_tables WHERE relname IN ('a351h_n', 'a351h_f') ORDER BY 1;

DROP TABLE a351h_n, a351h_f;
