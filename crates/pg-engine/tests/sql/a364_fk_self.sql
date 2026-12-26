-- A table that references itself, changed by one statement in one session: the actions of a changed key write rows the
-- same statement's other checks and actions then read, each of these a command of its own. (Under REPEATABLE READ and
-- SERIALIZABLE the check of a reference didn't find the row an action had just written: 23503.)
SET client_min_messages = warning;
CREATE TABLE a364_forms (form text, ddl text);
INSERT INTO a364_forms VALUES
 ('cascade', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE CASCADE ON UPDATE CASCADE)'),
 ('set null', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE SET NULL ON UPDATE CASCADE)'),
 ('set default', 'CREATE TABLE z (id int PRIMARY KEY, r int DEFAULT 8 REFERENCES z ON DELETE SET DEFAULT ON UPDATE SET DEFAULT)'),
 ('update set null', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE CASCADE ON UPDATE SET NULL)'),
 ('no action', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z)'),
 ('restrict', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE RESTRICT ON UPDATE RESTRICT)'),
 ('no primary key', 'CREATE TABLE z (id int UNIQUE, r int, FOREIGN KEY (r) REFERENCES z (id) ON DELETE CASCADE ON UPDATE CASCADE)'),
 ('partitioned', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE CASCADE ON UPDATE CASCADE) PARTITION BY RANGE (id);
   CREATE TABLE z1 PARTITION OF z FOR VALUES FROM (0) TO (50); CREATE TABLE z2 PARTITION OF z FOR VALUES FROM (50) TO (100)'),
 ('a trigger writes', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE CASCADE ON UPDATE CASCADE);
   CREATE FUNCTION z_too() RETURNS trigger LANGUAGE plpgsql AS ''BEGIN INSERT INTO z VALUES (NEW.id + 60, NEW.id) ON CONFLICT DO NOTHING; RETURN NULL; END'';
   CREATE TRIGGER z_too AFTER UPDATE ON z FOR EACH ROW WHEN (NEW.id < 60) EXECUTE FUNCTION z_too()'),
 ('a trigger writes before', 'CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE CASCADE ON UPDATE CASCADE);
   CREATE FUNCTION z_new() RETURNS trigger LANGUAGE plpgsql AS ''BEGIN INSERT INTO z VALUES (NEW.id + 50, NEW.id) ON CONFLICT DO NOTHING; RETURN NEW; END'';
   CREATE TRIGGER z_new BEFORE UPDATE OF id ON z FOR EACH ROW WHEN (pg_trigger_depth() = 0) EXECUTE FUNCTION z_new()');
CREATE TABLE a364_tables (name text, form text, had text);
INSERT INTO a364_tables SELECT format('a364_%s_%s', f.i, h.i), form, had FROM (SELECT row_number() OVER () i, form FROM a364_forms) f,
  unnest(ARRAY['(1,1)', '(1,NULL),(2,1)', '(1,2),(2,1)', '(1,8),(2,1),(3,1),(8,4),(4,2)']) WITH ORDINALITY h(had, i);
DO $$ DECLARE t a364_tables; d text; BEGIN
  FOR t IN SELECT * FROM a364_tables LOOP
    SELECT ddl INTO d FROM a364_forms WHERE form = t.form;
    EXECUTE 'CREATE SCHEMA ' || t.name; PERFORM set_config('search_path', t.name || ', public', true);
    EXECUTE d; EXECUTE 'INSERT INTO z VALUES ' || t.had;
  END LOOP;
END $$;
-- Each case undone (a subtransaction): what the statement said, and the rows after it.
CREATE FUNCTION a364_all() RETURNS TABLE (form text, had text, did text, said text, has text) LANGUAGE plpgsql AS $$
DECLARE t a364_tables; n bigint;
BEGIN
  FOR t IN SELECT * FROM a364_tables LOOP
    PERFORM set_config('search_path', t.name || ', public', true);
    FOREACH did IN ARRAY ARRAY['UPDATE z SET id = id + 20', 'UPDATE z SET id = id + 20 WHERE id = 1', 'UPDATE z SET id = id + 20 WHERE id < 4',
        'UPDATE z SET id = id + 20, r = id + 20', 'UPDATE z SET r = id', 'DELETE FROM z WHERE id = 1', 'DELETE FROM z WHERE id < 4', 'DELETE FROM z',
        'WITH d AS (DELETE FROM z WHERE id = 1 RETURNING *) INSERT INTO z SELECT id + 30, id + 30 FROM d'] LOOP
      BEGIN
        BEGIN
          EXECUTE did;
          GET DIAGNOSTICS n = ROW_COUNT;
          said := n;
        EXCEPTION WHEN OTHERS THEN
          said := SQLSTATE || ' ' || SQLERRM;
        END;
        EXECUTE 'SELECT string_agg(format(''(%s,%s)'', id, r), '','' ORDER BY id) FROM z' INTO has;
        RAISE EXCEPTION USING ERRCODE = 'U0001';
      EXCEPTION WHEN SQLSTATE 'U0001' THEN
      END;
      form := t.form; had := t.had;
      RETURN NEXT;
    END LOOP;
  END LOOP;
END $$;
SET default_transaction_isolation = 'repeatable read';
SELECT * FROM a364_all();
-- (The other two levels: nothing else.)
CREATE TABLE a364_rr AS SELECT * FROM a364_all();
SET default_transaction_isolation = 'serializable';
SELECT * FROM a364_all() EXCEPT ALL TABLE a364_rr;
SET default_transaction_isolation = 'read committed';
SELECT * FROM a364_all() EXCEPT ALL TABLE a364_rr;
-- As statements of their own, checked at once and at COMMIT.
CREATE TABLE z (id int PRIMARY KEY, r int REFERENCES z ON DELETE SET NULL ON UPDATE CASCADE);
CREATE TABLE later (id int PRIMARY KEY, r int REFERENCES later ON DELETE CASCADE ON UPDATE CASCADE DEFERRABLE INITIALLY DEFERRED);
CREATE FUNCTION again(rows text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE had text; BEGIN
  SELECT string_agg(format('(%s,%s)', id, r), ',' ORDER BY id) INTO had FROM later;
  DELETE FROM later; EXECUTE 'INSERT INTO later VALUES ' || rows; RETURN had; END $$;
SET default_transaction_isolation = 'repeatable read';
SELECT again('(1,1)');
UPDATE later SET id = id + 20;
SELECT again('(1,1)');
UPDATE later SET id = id + 20 WHERE id = 1;
SELECT again('(1,1)');
UPDATE later SET id = id + 20 WHERE id < 4;
SELECT again('(1,1)');
DELETE FROM later WHERE id = 1;
SELECT again('(1,1)');
UPDATE later SET r = id;
SELECT again('(1,1)');
UPDATE later SET id = 9 - id, r = 9 - r;
SELECT again('(1,NULL),(2,1)');
UPDATE later SET id = id + 20;
SELECT again('(1,NULL),(2,1)');
UPDATE later SET id = id + 20 WHERE id = 1;
SELECT again('(1,NULL),(2,1)');
UPDATE later SET id = id + 20 WHERE id < 4;
SELECT again('(1,NULL),(2,1)');
DELETE FROM later WHERE id = 1;
SELECT again('(1,NULL),(2,1)');
UPDATE later SET r = id;
SELECT again('(1,NULL),(2,1)');
UPDATE later SET id = 9 - id, r = 9 - r;
SELECT again('(1,2),(2,1)');
UPDATE later SET id = id + 20;
SELECT again('(1,2),(2,1)');
UPDATE later SET id = id + 20 WHERE id = 1;
SELECT again('(1,2),(2,1)');
UPDATE later SET id = id + 20 WHERE id < 4;
SELECT again('(1,2),(2,1)');
DELETE FROM later WHERE id = 1;
SELECT again('(1,2),(2,1)');
UPDATE later SET r = id;
SELECT again('(1,2),(2,1)');
UPDATE later SET id = 9 - id, r = 9 - r;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
UPDATE later SET id = id + 20;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
UPDATE later SET id = id + 20 WHERE id = 1;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
UPDATE later SET id = id + 20 WHERE id < 4;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
DELETE FROM later WHERE id = 1;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
UPDATE later SET r = id;
SELECT again('(1,8),(2,1),(3,1),(8,4),(4,2)');
UPDATE later SET id = 9 - id, r = 9 - r;
SELECT again('(1,1),(2,1),(3,2)');
INSERT INTO z TABLE later;
UPDATE z SET id = id + 1 WHERE id = 3;
UPDATE z SET id = id + 20;
TABLE z ORDER BY id;
BEGIN;
UPDATE z SET id = id + 20 WHERE id < 24 RETURNING *;
UPDATE z SET id = id + 20 RETURNING *;
DELETE FROM z WHERE id = 61;
COMMIT;
TABLE z ORDER BY id;
BEGIN;
UPDATE later SET id = id + 20 WHERE id < 3;
UPDATE later SET r = 77 WHERE id = 3;
INSERT INTO later VALUES (77, 21);
SAVEPOINT s;
DELETE FROM later WHERE id = 77;
ROLLBACK TO s;
UPDATE later SET id = 78 WHERE id = 77;
COMMIT;
TABLE later ORDER BY id;
BEGIN;
UPDATE later SET r = 99 WHERE id = 3;
COMMIT;
TABLE later ORDER BY id;
-- Through a table between: both actions of one statement write the row, and each checks what the other wrote.
CREATE TABLE tenant (id int PRIMARY KEY);
CREATE TABLE member (id int PRIMARY KEY, t int REFERENCES tenant ON DELETE CASCADE ON UPDATE CASCADE, UNIQUE (id, t));
CREATE TABLE note (id int PRIMARY KEY, m int, t int REFERENCES tenant ON DELETE CASCADE ON UPDATE CASCADE,
  FOREIGN KEY (m, t) REFERENCES member (id, t) ON DELETE CASCADE ON UPDATE CASCADE);
INSERT INTO tenant VALUES (1), (2); INSERT INTO member VALUES (1, 1), (2, 1), (3, 2); INSERT INTO note VALUES (1, 1, 1), (2, 2, 1), (3, 3, 2);
SET default_transaction_isolation = 'read committed';
UPDATE tenant SET id = id + 10;
BEGIN; UPDATE tenant SET id = id + 100 WHERE id = (SELECT min(id) FROM tenant); UPDATE member SET id = id + 10; COMMIT;
SELECT note.*, member.t = note.t AS same FROM note JOIN member ON member.id = m ORDER BY 1;
SET default_transaction_isolation = 'repeatable read';
UPDATE tenant SET id = id + 10;
BEGIN; UPDATE tenant SET id = id + 100 WHERE id = (SELECT min(id) FROM tenant); UPDATE member SET id = id + 10; COMMIT;
SELECT note.*, member.t = note.t AS same FROM note JOIN member ON member.id = m ORDER BY 1;
SET default_transaction_isolation = 'serializable';
UPDATE tenant SET id = id + 10;
BEGIN; UPDATE tenant SET id = id + 100 WHERE id = (SELECT min(id) FROM tenant); UPDATE member SET id = id + 10; COMMIT;
SELECT note.*, member.t = note.t AS same FROM note JOIN member ON member.id = m ORDER BY 1;
DELETE FROM tenant WHERE id = (SELECT min(id) FROM tenant);
TABLE member ORDER BY id;
TABLE note ORDER BY id;
