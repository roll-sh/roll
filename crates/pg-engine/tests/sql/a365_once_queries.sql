-- A sub-select written twice: the ORDER BY's, a DISTINCT ON's and a window's is the select list's first, whose value it takes; another one in the select list draws its own (findTargetlistEntrySQL99).
SET client_min_messages = error; CREATE SCHEMA a365osq; SET search_path = a365osq;
SET client_min_messages = error; CREATE TABLE u (id int, c int); INSERT INTO u SELECT g, g % 3 FROM generate_series(1, 6) g; CREATE SEQUENCE sq; ANALYZE u;
SELECT id, (SELECT nextval('sq')) k, row_number() OVER (PARTITION BY (SELECT nextval('sq')) ORDER BY id) FROM u ORDER BY id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, (SELECT nextval('sq') + 0 * u.id) k, count(*) OVER (PARTITION BY (SELECT nextval('sq') + 0 * u.id)) FROM u ORDER BY id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, (SELECT nextval('sq') + 0 * u.id) k, (SELECT nextval('sq') + 0 * u.id) l, count(*) OVER (PARTITION BY (SELECT nextval('sq') + 0 * u.id)) FROM u ORDER BY id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, (SELECT nextval('sq') % 2 + 0 * u.id) + 10 k, sum(id) OVER (PARTITION BY (SELECT nextval('sq') % 2 + 0 * u.id)), sum(id) OVER (ORDER BY (SELECT nextval('sq') % 2 + 0 * u.id), id) FROM u ORDER BY id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, rank() OVER (ORDER BY (SELECT nextval('sq') % 3 + 0 * u.id)) FROM u ORDER BY (SELECT nextval('sq') % 3 + 0 * u.id), id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT DISTINCT ON ((SELECT nextval('sq') % 2 + 0 * u.id)) (SELECT nextval('sq') % 2 + 0 * u.id) k, id FROM u ORDER BY (SELECT nextval('sq') % 2 + 0 * u.id), id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT DISTINCT ON ((SELECT nextval('sq') % 2 + 0 * u.id)) (SELECT nextval('sq') % 2 + 0 * u.id) k, count(*) OVER (PARTITION BY (SELECT nextval('sq') % 2 + 0 * u.id)) FROM u ORDER BY 1; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, (SELECT nextval('sq') % 2 + 0 * u.id) k FROM u ORDER BY (SELECT nextval('sq') % 2 + 0 * u.id), id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, abs((SELECT nextval('sq') + 0 * u.id)) k, count(*) OVER (PARTITION BY abs((SELECT nextval('sq') + 0 * u.id)) % 2), abs((SELECT nextval('sq') + 0 * u.id)) % 2 l FROM u ORDER BY id; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT c, (SELECT nextval('sq') % 2 + 0 * u.c) k, count(*) OVER (PARTITION BY (SELECT nextval('sq') % 2 + 0 * u.c)) FROM u GROUP BY c ORDER BY c; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT (SELECT nextval('sq') % 2 + 0 * u.id) k, count(*), sum(count(*)) OVER (PARTITION BY (SELECT nextval('sq') % 2 + 0 * u.id)) FROM u GROUP BY (SELECT nextval('sq') % 2 + 0 * u.id) ORDER BY 1; SELECT last_value FROM sq; ALTER SEQUENCE sq RESTART;
SELECT id, (SELECT nextval('sq') % 2 + 0 * u.id)::text COLLATE "C" k, count(*) OVER (PARTITION BY (SELECT nextval('sq') % 2 + 0 * u.id)::text COLLATE "C") FROM u ORDER BY id; SELECT last_value FROM sq;
DROP SCHEMA a365osq CASCADE;
