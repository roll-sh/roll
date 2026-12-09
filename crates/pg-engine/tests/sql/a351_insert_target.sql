-- A session's insertion target (smgr_targblock) after DDL, as in PostgreSQL 18.6. A change of
-- a table's relcache entry (its options, columns, indexes, triggers, privileges, statistics)
-- makes the session forget the page it was inserting on: at the change's command end, and
-- again when its transaction ends either way; its next row then goes where the free space map
-- points. COMMENT, plain VACUUM and a read leave it. Each table has pages 3, 8 and 12 emptied
-- and vacuumed: the first wide row goes to 3 (the free space map's first); a kept target puts
-- the next there too, a forgotten one sends it to 8, then 12.


CREATE TABLE a351t_set_ff (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_set_ff SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_set_ff WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_set_ff;
INSERT INTO a351t_set_ff VALUES (9000, repeat('z', 1000));
ALTER TABLE a351t_set_ff SET (fillfactor = 100);
INSERT INTO a351t_set_ff VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_set_ff VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_set_ff WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_comment (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_comment SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_comment WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_comment;
INSERT INTO a351t_comment VALUES (9000, repeat('z', 1000));
COMMENT ON TABLE a351t_comment IS 'x';
INSERT INTO a351t_comment VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_comment VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_comment WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_grant (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_grant SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_grant WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_grant;
INSERT INTO a351t_grant VALUES (9000, repeat('z', 1000));
GRANT SELECT ON a351t_grant TO PUBLIC;
INSERT INTO a351t_grant VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_grant VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_grant WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_idx (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_idx SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_idx WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_idx;
INSERT INTO a351t_idx VALUES (9000, repeat('z', 1000));
CREATE INDEX ON a351t_idx (id);
INSERT INTO a351t_idx VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_idx VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_idx WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_analyze (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_analyze SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_analyze WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_analyze;
INSERT INTO a351t_analyze VALUES (9000, repeat('z', 1000));
ANALYZE a351t_analyze;
INSERT INTO a351t_analyze VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_analyze VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_analyze WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_add_col (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_add_col SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_add_col WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_add_col;
INSERT INTO a351t_add_col VALUES (9000, repeat('z', 1000));
ALTER TABLE a351t_add_col ADD COLUMN extra int;
INSERT INTO a351t_add_col VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_add_col VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_add_col WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_vacuum (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_vacuum SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_vacuum WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_vacuum;
INSERT INTO a351t_vacuum VALUES (9000, repeat('z', 1000));
VACUUM a351t_vacuum;
INSERT INTO a351t_vacuum VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_vacuum VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_vacuum WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_stats (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_stats SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_stats WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_stats;
INSERT INTO a351t_stats VALUES (9000, repeat('z', 1000));
ALTER TABLE a351t_stats ALTER COLUMN id SET STATISTICS 50;
INSERT INTO a351t_stats VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_stats VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_stats WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_trigger (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_trigger SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_trigger WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_trigger;
INSERT INTO a351t_trigger VALUES (9000, repeat('z', 1000));
CREATE TRIGGER a351t_trigger_trg BEFORE UPDATE ON a351t_trigger FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger();
INSERT INTO a351t_trigger VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_trigger VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_trigger WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_rename (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_rename SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_rename WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_rename;
INSERT INTO a351t_rename VALUES (9000, repeat('z', 1000));
ALTER TABLE a351t_rename RENAME COLUMN pad TO pad2;
INSERT INTO a351t_rename VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_rename VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_rename WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351t_sel (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351t_sel SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351t_sel WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351t_sel;
INSERT INTO a351t_sel VALUES (9000, repeat('z', 1000));
SELECT count(*) FROM a351t_sel;
INSERT INTO a351t_sel VALUES (9001, repeat('z', 1000));
INSERT INTO a351t_sel VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351t_sel WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351x_set_ff (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351x_set_ff SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351x_set_ff WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351x_set_ff;
INSERT INTO a351x_set_ff VALUES (9000, repeat('z', 1000));
BEGIN;
ALTER TABLE a351x_set_ff SET (fillfactor = 100);
INSERT INTO a351x_set_ff VALUES (9001, repeat('z', 1000));
COMMIT;
INSERT INTO a351x_set_ff VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351x_set_ff WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351r_set_ff (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351r_set_ff SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351r_set_ff WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351r_set_ff;
INSERT INTO a351r_set_ff VALUES (9000, repeat('z', 1000));
BEGIN;
ALTER TABLE a351r_set_ff SET (fillfactor = 100);
INSERT INTO a351r_set_ff VALUES (9001, repeat('z', 1000));
ROLLBACK;
INSERT INTO a351r_set_ff VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351r_set_ff WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351x_idx (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351x_idx SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351x_idx WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351x_idx;
INSERT INTO a351x_idx VALUES (9000, repeat('z', 1000));
BEGIN;
CREATE INDEX ON a351x_idx (id);
INSERT INTO a351x_idx VALUES (9001, repeat('z', 1000));
COMMIT;
INSERT INTO a351x_idx VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351x_idx WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351r_idx (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351r_idx SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351r_idx WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351r_idx;
INSERT INTO a351r_idx VALUES (9000, repeat('z', 1000));
BEGIN;
CREATE INDEX ON a351r_idx (id);
INSERT INTO a351r_idx VALUES (9001, repeat('z', 1000));
ROLLBACK;
INSERT INTO a351r_idx VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351r_idx WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351x_grant (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351x_grant SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351x_grant WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351x_grant;
INSERT INTO a351x_grant VALUES (9000, repeat('z', 1000));
BEGIN;
GRANT SELECT ON a351x_grant TO PUBLIC;
INSERT INTO a351x_grant VALUES (9001, repeat('z', 1000));
COMMIT;
INSERT INTO a351x_grant VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351x_grant WHERE id >= 9000 ORDER BY id;

CREATE TABLE a351r_grant (id int, pad text) WITH (autovacuum_enabled = off);
INSERT INTO a351r_grant SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i;
DELETE FROM a351r_grant WHERE (ctid::text::point)[0] IN (3, 8, 12);
VACUUM a351r_grant;
INSERT INTO a351r_grant VALUES (9000, repeat('z', 1000));
BEGIN;
GRANT SELECT ON a351r_grant TO PUBLIC;
INSERT INTO a351r_grant VALUES (9001, repeat('z', 1000));
ROLLBACK;
INSERT INTO a351r_grant VALUES (9002, repeat('z', 1000));
SELECT id, (ctid::text::point)[0]::int AS page FROM a351r_grant WHERE id >= 9000 ORDER BY id;
