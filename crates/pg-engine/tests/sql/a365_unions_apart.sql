-- A UNION ALL whose arms have different types, or another set operation among them, isn't merged into the query it is read in: each of its
-- columns is computed, read or not, and can fail. One of like arms is, and what nothing reads of it isn't computed.
CREATE SCHEMA a365_ua; SET search_path = a365_ua;
CREATE TABLE b(id int, x text); INSERT INTO b VALUES (1,'a'),(2,'b'); CREATE TABLE s(id int, z int); INSERT INTO s VALUES (1,0),(2,1); CREATE TABLE l(n int); CREATE TABLE r0(id int, x bigint); CREATE RULE i AS ON INSERT TO r0 DO INSTEAD INSERT INTO l VALUES (new.id);
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k;
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1 FROM s) k;
INSERT INTO l SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k;
INSERT INTO r0 SELECT id, 1 / z FROM s UNION ALL SELECT 2, 1::bigint;
SELECT id FROM b WHERE EXISTS (SELECT 1 FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k WHERE k.id = b.id);
SELECT b.id FROM b JOIN (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k USING (id);
CREATE VIEW v AS SELECT id, 1 / z q FROM s UNION ALL SELECT id, 1::bigint FROM s; SELECT id FROM v;
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL (SELECT id, 1 FROM s UNION SELECT 3, 3)) k;
SELECT id FROM (SELECT id, (1 / z)::numeric(4,1) FROM s UNION ALL SELECT id, 1::numeric(5,2) FROM s) k;
INSERT INTO r0 SELECT id, 1 / z FROM s UNION ALL SELECT 2, 1; SELECT * FROM l ORDER BY n;
SELECT count(*) FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k;
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k LIMIT 0;
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, 1::bigint FROM s) k WHERE id > 5;
SELECT id FROM (SELECT id, 1 / z FROM s UNION ALL SELECT id, NULL FROM s) k ORDER BY id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT id FROM (SELECT id, z FROM s UNION ALL SELECT id, 1 FROM s) k;
