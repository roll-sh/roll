-- Rows inserted after an UPDATE's new versions went on the page being filled come after them,
-- each row with a ctid of its own (PostgreSQL 18.6): a table keyed by row ids and one with a
-- primary key. After each step no two rows share a ctid; then the ctids around the page and the
-- scan's order over it (read as one value: the harness sorts an unordered result's rows).

CREATE TABLE a351f_ri (id int, v int) WITH (autovacuum_enabled = off);
CREATE TABLE a351f_rp (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);

INSERT INTO a351f_ri SELECT g, g FROM generate_series(1, 3000) g;
INSERT INTO a351f_rp SELECT g, g FROM generate_series(1, 3000) g;
SELECT ctid, count(*) FROM a351f_ri GROUP BY ctid HAVING count(*) > 1;
SELECT ctid, count(*) FROM a351f_rp GROUP BY ctid HAVING count(*) > 1;

UPDATE a351f_ri SET v = v + 1 WHERE id IN (5, 6, 7);
UPDATE a351f_rp SET v = v + 1 WHERE id IN (5, 6, 7);
SELECT ctid, count(*) FROM a351f_ri GROUP BY ctid HAVING count(*) > 1;
SELECT ctid, count(*) FROM a351f_rp GROUP BY ctid HAVING count(*) > 1;

INSERT INTO a351f_ri SELECT g, g FROM generate_series(3001, 3010) g;
INSERT INTO a351f_rp SELECT g, g FROM generate_series(3001, 3010) g;
SELECT ctid, count(*) FROM a351f_ri GROUP BY ctid HAVING count(*) > 1;
SELECT ctid, count(*) FROM a351f_rp GROUP BY ctid HAVING count(*) > 1;

-- A second UPDATE and INSERT on the same page.
UPDATE a351f_ri SET v = v + 1 WHERE id IN (3001, 3002);
UPDATE a351f_rp SET v = v + 1 WHERE id IN (3001, 3002);
INSERT INTO a351f_ri SELECT g, g FROM generate_series(3011, 3015) g;
INSERT INTO a351f_rp SELECT g, g FROM generate_series(3011, 3015) g;
SELECT ctid, count(*) FROM a351f_ri GROUP BY ctid HAVING count(*) > 1;
SELECT ctid, count(*) FROM a351f_rp GROUP BY ctid HAVING count(*) > 1;

SELECT ctid, id FROM a351f_ri WHERE id IN (5, 3000, 3001, 3010, 3011, 3015) ORDER BY id;
SELECT ctid, id FROM a351f_rp WHERE id IN (5, 3000, 3001, 3010, 3011, 3015) ORDER BY id;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM a351f_ri OFFSET 2996) s;
SELECT string_agg(id::text, ',') FROM (SELECT id FROM a351f_rp OFFSET 2996) s;

DROP TABLE a351f_ri, a351f_rp;
