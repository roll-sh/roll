-- Array elements longer than a page as a GIN index's keys: compressed they fit, and that is what the index's size counts.
CREATE TABLE g(id int, v text[]);
INSERT INTO g SELECT i, ARRAY[i || repeat('lorem ipsum ', 1666), 'k' || i % 3] FROM generate_series(1, 400) i;
CREATE INDEX gi ON g USING gin (v);
SELECT pg_relation_size('gi');
INSERT INTO g SELECT i, ARRAY[i || repeat('dolor sit amet ', 300)] FROM generate_series(401, 500) i;
VACUUM g;
SELECT pg_relation_size('gi');
SET enable_seqscan = off;
SELECT count(*) FROM g WHERE v @> ARRAY['k1'];
SELECT id FROM g WHERE v @> ARRAY[7 || repeat('lorem ipsum ', 1666)];
RESET enable_seqscan;
INSERT INTO g SELECT 501, ARRAY[string_agg(md5(i::text), '')] FROM generate_series(1, 100) i;
CREATE TABLE w(v tsvector);
INSERT INTO w SELECT ('''' || i || repeat('ab', 700) || '''')::tsvector FROM generate_series(1, 300) i;
CREATE INDEX wi ON w USING gin (v);
SELECT pg_relation_size('wi');
DROP TABLE g, w;
