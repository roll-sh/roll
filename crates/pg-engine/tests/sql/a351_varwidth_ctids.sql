-- A table too big to model (420,000 rows, past the model's 400,000 versions) whose rows vary
-- in width: an UPDATE's new version that stays on its old one's page (a HOT update, after an
-- on-access prune made room) takes that page's next line pointer, past every row the page
-- holds (PostgreSQL 18.6), never one another row has. Three UPDATE passes over the same pages;
-- a DELETE by a ctid two rows had; HOT and new-page updates counted. (Agent 362's repro:
-- before, 338 rows shared a ctid with another.)

CREATE TABLE a351v_y (k text PRIMARY KEY, id int NOT NULL, c float8) WITH (autovacuum_enabled = off);
INSERT INTO a351v_y SELECT repeat('k', i % 11) || i, i, i / 7.0 FROM generate_series(1, 420000) i;
SELECT id, ctid FROM a351v_y WHERE id IN (1000, 1007, 1063, 1064) ORDER BY id;
UPDATE a351v_y SET c = c + 0.1 WHERE id % 500 = 0;
UPDATE a351v_y SET c = c + 0.2 WHERE id % 500 = 7;
SELECT count(*), count(DISTINCT ctid) FROM a351v_y;
SELECT id, ctid FROM a351v_y WHERE id IN (1000, 1007, 1064, 2007, 2116, 17506, 17507) ORDER BY id;
SELECT md5(string_agg(id || ':' || ctid::text, ',' ORDER BY id)) FROM a351v_y;
UPDATE a351v_y SET c = c + 0.3 WHERE id % 500 IN (0, 7, 64);
SELECT count(*), count(DISTINCT ctid) FROM a351v_y;
SELECT md5(string_agg(id || ':' || ctid::text, ',' ORDER BY id)) FROM a351v_y;
SELECT pg_stat_force_next_flush();
SELECT n_tup_upd, n_tup_hot_upd, n_tup_newpage_upd FROM pg_stat_user_tables WHERE relname = 'a351v_y';
DELETE FROM a351v_y WHERE ctid = '(13,137)' RETURNING id;
SELECT count(*), count(DISTINCT ctid) FROM a351v_y;
