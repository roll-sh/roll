-- Where rows go as a table's fillfactor changes between statements, as in PostgreSQL 18.6:
-- inside a transaction (SET, RESET) an UPDATE whose new version doesn't fit on its page and an
-- INSERT take a page with room under the fillfactor read then, and a rolled-back SET's rows go
-- with it, leaving the rest where they were; after a committed SET the moved UPDATEs and an
-- INSERT search for a page afresh (the relcache invalidation dropped the session's insertion
-- target: a351_insert_target).

CREATE TABLE a351f (id int PRIMARY KEY, t text) WITH (fillfactor = 100, autovacuum_enabled = off);
INSERT INTO a351f SELECT i, repeat('a', 100) FROM generate_series(1, 2000) i;
UPDATE a351f SET t = repeat('b', 300) WHERE id % 50 = 1;
BEGIN;
ALTER TABLE a351f SET (fillfactor = 30);
UPDATE a351f SET t = repeat('c', 300) WHERE id % 50 = 2;
INSERT INTO a351f SELECT i, repeat('d', 100) FROM generate_series(2001, 2100) i;
ALTER TABLE a351f RESET (fillfactor);
UPDATE a351f SET t = repeat('e', 300) WHERE id % 50 = 3;
COMMIT;
ALTER TABLE a351f SET (fillfactor = 60);
UPDATE a351f SET t = repeat('f', 300) WHERE id % 50 = 4;
INSERT INTO a351f SELECT i, repeat('g', 100) FROM generate_series(2101, 2200) i;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a351f;
SELECT CASE WHEN id > 2000 THEN -1 ELSE id % 50 END AS k, md5(string_agg(ctid::text, ',' ORDER BY id)) FROM a351f GROUP BY 1 ORDER BY 1;
SELECT id, ctid FROM a351f WHERE id % 50 BETWEEN 1 AND 4 AND id <= 104 ORDER BY id;
SELECT id, ctid FROM a351f WHERE id IN (2001, 2050, 2100, 2101, 2200) ORDER BY id;
SELECT pg_relation_size('a351f') / 8192 AS pages;
BEGIN;
ALTER TABLE a351f SET (fillfactor = 20);
INSERT INTO a351f SELECT i, repeat('h', 100) FROM generate_series(2201, 2300) i;
SELECT max((ctid::text::point)[0])::int AS last_page, count(*) FROM a351f WHERE id > 2200;
ROLLBACK;
SELECT md5(string_agg(ctid::text, ',' ORDER BY id)), count(*) FROM a351f;
