-- What a statement's WITH writes, beside the action of an INSTEAD rule: written last where nothing reads it, as beside a plain statement.
CREATE SCHEMA a365_wr; SET search_path = a365_wr;
CREATE TABLE b(id int, x text); CREATE TABLE l(n serial, t text); CREATE FUNCTION rs() RETURNS void LANGUAGE sql AS $$TRUNCATE b, l RESTART IDENTITY; INSERT INTO b VALUES (1,'a'),(2,'b'),(3,'c')$$; CREATE FUNCTION st() RETURNS text LANGUAGE sql AS $$SELECT concat((SELECT string_agg(id||x, ',' ORDER BY id, x) FROM b), ' | ', (SELECT string_agg(t, ' ' ORDER BY n) FROM l))$$;
CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN INSERT INTO l(t) VALUES (TG_OP || coalesce(NEW.x, OLD.x)); RETURN coalesce(NEW, OLD); END$$; CREATE TRIGGER tg BEFORE INSERT OR UPDATE OR DELETE ON b FOR EACH ROW EXECUTE FUNCTION tg();
CREATE VIEW vi AS SELECT * FROM b; CREATE RULE i AS ON INSERT TO vi DO INSTEAD INSERT INTO b VALUES (new.id + 100, new.x) RETURNING *; CREATE RULE u AS ON UPDATE TO vi DO INSTEAD UPDATE b SET x = new.x || '!' WHERE id = old.id RETURNING *; CREATE RULE d AS ON DELETE TO vi DO INSTEAD DELETE FROM b WHERE id = old.id RETURNING *;
CREATE VIEW au AS SELECT * FROM b; CREATE TABLE t(id int, x text); INSERT INTO t VALUES (1,'t'),(2,'u'); CREATE RULE a AS ON UPDATE TO t DO ALSO UPDATE b SET x = 'also' WHERE id = new.id;
-- plain, for the order
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE b SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE au SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE vi SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c' RETURNING id) UPDATE vi SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c' RETURNING id) UPDATE vi SET x = 'z' WHERE id IN (SELECT id FROM q); SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') DELETE FROM vi WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM b) UPDATE vi SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM b) DELETE FROM vi WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') INSERT INTO vi VALUES (9, 'n'); SELECT st();
SELECT rs(); WITH q AS (INSERT INTO b VALUES (8, 'w')) INSERT INTO vi VALUES (9, 'n'); SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE t SET x = 'y' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE vi SET x = 'c' WHERE id < 3 RETURNING id) UPDATE b SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE vi SET x = 'c' WHERE id < 3) UPDATE b SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE vi SET x = 'c' WHERE id < 3) SELECT * FROM b ORDER BY 1; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c'), r AS (UPDATE b SET x = 'd') UPDATE vi SET x = 'z' WHERE id = 2; SELECT st();
-- the WITH read by the statement, by several, in two levels of rules, with a condition, a RETURNING, into another table
SELECT rs(); WITH q AS (UPDATE b SET x = 'c' RETURNING id, x) UPDATE vi SET x = q.x || 'z' FROM q WHERE vi.id = q.id AND q.id < 3; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM b WHERE id = 1 RETURNING id, x), r AS (UPDATE b SET x = 'r' WHERE id = 3) UPDATE vi SET x = 'z' || (SELECT x FROM q) WHERE id >= 2 RETURNING *; SELECT st();
SELECT rs(); WITH q AS (INSERT INTO b VALUES (7, 'w') RETURNING *) INSERT INTO vi SELECT id + 1, x FROM q; SELECT st();
SELECT rs(); WITH q AS (INSERT INTO b VALUES (7, 'w') RETURNING *) DELETE FROM vi USING q WHERE vi.id < q.id - 5 RETURNING vi.*; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c'), s AS (SELECT count(*) c FROM b) UPDATE vi SET x = 's' || (SELECT c FROM s) WHERE id = 1 RETURNING *; SELECT st();
CREATE VIEW v2 AS SELECT id, x FROM vi; SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE v2 SET x = 'z' WHERE id = 2 RETURNING *; SELECT st(); SELECT rs(); WITH q AS (DELETE FROM b) INSERT INTO v2 VALUES (5, 'e') RETURNING *; SELECT st();
CREATE VIEW v3 AS SELECT * FROM b; CREATE RULE u3 AS ON UPDATE TO v3 DO INSTEAD UPDATE v2 SET x = new.x || '3' WHERE id = old.id; SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE v3 SET x = 'z' WHERE id = 2; SELECT st();
CREATE VIEW v4 AS SELECT * FROM b; CREATE RULE n4 AS ON UPDATE TO v4 DO INSTEAD NOTHING; SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE v4 SET x = 'z' WHERE id = 2; SELECT st();
CREATE VIEW v5 AS SELECT * FROM b; CREATE RULE s5 AS ON UPDATE TO v5 DO INSTEAD SELECT old.id, new.x, (SELECT count(*) FROM b WHERE x = 'c'); SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE v5 SET x = 'z' WHERE id = 2; SELECT st();
CREATE VIEW v6 AS SELECT * FROM b; CREATE RULE a6 AS ON UPDATE TO v6 DO INSTEAD (UPDATE b SET x = new.x WHERE id = old.id; INSERT INTO l(t) VALUES ('second')); SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE v6 SET x = 'z' WHERE id = 2; SELECT st();
CREATE FUNCTION fw() RETURNS text LANGUAGE plpgsql AS $$BEGIN WITH q AS (UPDATE b SET x = 'c') UPDATE vi SET x = 'z' WHERE id = 2; RETURN st(); END$$; SELECT rs(); SELECT fw(); PREPARE pw AS WITH q AS (UPDATE b SET x = 'c') UPDATE vi SET x = 'z' WHERE id = $1; SELECT rs(); EXECUTE pw(2); SELECT st();
-- an action with a WITH of its own: the statement's is written before it, the last of all first
CREATE VIEW w1 AS SELECT * FROM b; CREATE RULE u1 AS ON UPDATE TO w1 DO INSTEAD WITH o AS (UPDATE b SET x = 'own' RETURNING id) UPDATE b SET x = new.x || '1' WHERE id = old.id RETURNING *; CREATE RULE d1 AS ON DELETE TO w1 DO INSTEAD WITH o AS (UPDATE b SET x = 'own'), o2 AS (INSERT INTO l(t) VALUES ('o2')) DELETE FROM b WHERE id = old.id RETURNING *;
CREATE RULE i1 AS ON INSERT TO w1 DO INSTEAD WITH o AS (DELETE FROM b WHERE id < 3 RETURNING id) INSERT INTO b VALUES (new.id, new.x || (SELECT count(*) FROM o)) RETURNING *;
SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE w1 SET x = 'z' WHERE id = 2; SELECT st(); SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE w1 SET x = 'z' WHERE id = 2 RETURNING *; SELECT st(); SELECT rs(); WITH q AS (DELETE FROM b), r AS (INSERT INTO l(t) VALUES ('r')) UPDATE w1 SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE b SET x = 'c' RETURNING id) DELETE FROM w1 WHERE id = 2; SELECT st(); SELECT rs(); WITH q AS (UPDATE b SET x = 'c' WHERE id = 1 RETURNING id), r AS (DELETE FROM b WHERE id = 3) DELETE FROM w1 USING q WHERE w1.id = q.id + 1; SELECT st(); SELECT rs(); WITH q AS (UPDATE b SET x = 'c') INSERT INTO w1 VALUES (9, 'n') RETURNING *; SELECT st();
CREATE VIEW w2 AS SELECT * FROM b; CREATE RULE u2 AS ON UPDATE TO w2 DO INSTEAD WITH o AS (SELECT count(*) c FROM b WHERE x = 'c') UPDATE b SET x = new.x || (SELECT c FROM o) WHERE id = old.id; SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE w2 SET x = 'z' WHERE id = 2; SELECT st();
CREATE VIEW w3 AS SELECT * FROM b; CREATE RULE u3 AS ON UPDATE TO w3 DO INSTEAD WITH o3 AS (INSERT INTO l(t) VALUES ('o3')) UPDATE w1 SET x = new.x || '3' WHERE id = old.id; SELECT rs(); WITH q AS (UPDATE b SET x = 'c') UPDATE w3 SET x = 'z' WHERE id = 2; SELECT st();
-- the WITH writes through the same rules (the reviewer's five of cand/a365-51)
CREATE VIEW vp AS SELECT * FROM vi WHERE id < 50;
SELECT rs(); WITH q AS (UPDATE vi SET x = 'c' WHERE id < 3 RETURNING id) UPDATE vi SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM vi WHERE id < 9 RETURNING id) DELETE FROM vi WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (UPDATE vp SET x = 'c' WHERE id < 3 RETURNING id) UPDATE vp SET x = 'z' WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM vi) DELETE FROM vp WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (DELETE FROM vp WHERE id < 9 RETURNING id) DELETE FROM vi WHERE id = 2; SELECT st();
SELECT rs(); WITH q AS (INSERT INTO vi VALUES (8, 'n')) INSERT INTO vi VALUES (7, 'o') RETURNING *; SELECT st();
SELECT rs(); WITH q AS (UPDATE vi SET x = 'c' WHERE id = 1 RETURNING *), r AS (DELETE FROM vp WHERE id = 3 RETURNING *) UPDATE vi SET x = (SELECT q.x || r.x FROM q, r) WHERE id = 2 RETURNING *; SELECT st();
SET client_min_messages = error; DROP SCHEMA a365_wr CASCADE;
