-- a row that doesn't belong to the partition it's put in, before a partitioned table's BEFORE ROW trigger:
-- given back as it came, it's the constraints' to refuse; changed (to the same values too), the trigger's
CREATE TABLE ag (a int NOT NULL, b int) PARTITION BY RANGE (a);
CREATE TABLE ag1 PARTITION OF ag FOR VALUES FROM (0) TO (10);
CREATE TABLE ag2 PARTITION OF ag FOR VALUES FROM (10) TO (20);
INSERT INTO ag VALUES (1, 1);
CREATE FUNCTION ag_same() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE FUNCTION ag_touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.b := NEW.b; RETURN NEW; END';
CREATE FUNCTION ag_back() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.a := NEW.a - 10; RETURN NEW; END';
CREATE TRIGGER t BEFORE INSERT OR UPDATE ON ag FOR EACH ROW EXECUTE FUNCTION ag_same();
INSERT INTO ag1 VALUES (15, 1);
INSERT INTO ag1 VALUES (NULL, 1);
UPDATE ag1 SET a = 15;
UPDATE ag1 SET a = NULL;
UPDATE ag SET a = 15 RETURNING tableoid::regclass, *;
UPDATE ag SET a = 1 RETURNING tableoid::regclass, *;
-- the next trigger changes it
CREATE TRIGGER u BEFORE INSERT ON ag FOR EACH ROW EXECUTE FUNCTION ag_touch();
INSERT INTO ag1 VALUES (15, 1);
INSERT INTO ag1 VALUES (5, 1) RETURNING *;
DROP TRIGGER u ON ag;
-- one that puts it right
CREATE TRIGGER u BEFORE INSERT ON ag FOR EACH ROW EXECUTE FUNCTION ag_back();
INSERT INTO ag1 VALUES (15, 2) RETURNING *;
INSERT INTO ag1 VALUES (25, 2);
INSERT INTO ag VALUES (5, 2);
DROP TRIGGER u ON ag;
DROP TRIGGER t ON ag;
-- a built-in one
CREATE TRIGGER t BEFORE UPDATE ON ag FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger();
UPDATE ag1 SET a = 15;
UPDATE ag1 SET a = a RETURNING *;
DROP TRIGGER t ON ag;
-- the partition's own trigger isn't asked
CREATE TRIGGER t BEFORE INSERT ON ag1 FOR EACH ROW EXECUTE FUNCTION ag_touch();
INSERT INTO ag1 VALUES (15, 1);
SELECT tableoid::regclass, * FROM ag ORDER BY a, b;
DROP TABLE ag;
DROP FUNCTION ag_same(), ag_touch(), ag_back();
