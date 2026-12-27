-- Which columns of the relation under it a write through a view reads, and which rights a lock needs (from the reviews of a365-34 and -34b).
CREATE ROLE a365t_a; CREATE ROLE a365t_b; CREATE SCHEMA a365t; GRANT ALL ON SCHEMA a365t TO PUBLIC; SET search_path = a365t;
CREATE TABLE t (id int PRIMARY KEY, x int, y int); INSERT INTO t VALUES (1, 1, 7); GRANT INSERT, UPDATE, DELETE, SELECT (id, x) ON t TO a365t_a;
CREATE TABLE v (id int PRIMARY KEY, x int, y int, g int GENERATED ALWAYS AS (y + 1) VIRTUAL); INSERT INTO v VALUES (1, 1, 7); GRANT INSERT, UPDATE, DELETE, SELECT (id, x) ON v TO a365t_a; SET ROLE a365t_a;
-- a sub-select over the same table reads a hidden column, the statement does not
CREATE VIEW s1 AS SELECT id, x, (SELECT max(t2.y) FROM t t2) m FROM t;
UPDATE s1 SET x = x RETURNING id;
DELETE FROM s1 WHERE id = 77;
UPDATE s1 SET x = 1;
UPDATE s1 SET x = x RETURNING m;
-- the same over granted columns only
CREATE VIEW s2 AS SELECT id, x, (SELECT max(t2.x) FROM t t2 WHERE t2.id = t.id) m FROM t;
UPDATE s2 SET x = x RETURNING id, m;
-- a virtual generated column beside it
SELECT max(v2.x) FROM v v2;
CREATE VIEW s3 AS SELECT id, x, (SELECT max(v2.x) FROM v v2) m FROM v;
UPDATE s3 SET x = x RETURNING id;
UPDATE s3 SET x = x RETURNING m;
UPDATE s3 SET x = 1;
CREATE VIEW s4 AS SELECT id, x FROM v; UPDATE s4 SET x = x RETURNING id;
-- ORDER BY a hidden column
CREATE VIEW s8 AS SELECT id, x FROM t ORDER BY y; SELECT id FROM s8; UPDATE s8 SET x = x RETURNING id; INSERT INTO s8 VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET x = 1;
-- a second view of the same owner over the same table, in a sub-select
CREATE VIEW h AS SELECT id, y FROM t; CREATE VIEW s9 AS SELECT id, x, (SELECT max(h.y) FROM h) m FROM t; UPDATE s9 SET x = x RETURNING id; CREATE VIEW s10 AS SELECT id, x FROM t WHERE x >= (SELECT min(t2.id) FROM t t2 WHERE t2.y IS NOT NULL); UPDATE s10 SET x = 1; UPDATE s10 SET x = x;
-- MERGE that does nothing, the caller may write only
CREATE VIEW n AS SELECT id, x FROM t; GRANT INSERT, UPDATE, DELETE ON n TO a365t_b; SET ROLE a365t_b; MERGE INTO n USING (VALUES (1)) k(k) ON n.id = k.k WHEN NOT MATCHED THEN DO NOTHING; MERGE INTO n USING (VALUES (1)) k(k) ON true WHEN MATCHED THEN DO NOTHING; RESET ROLE; GRANT SELECT ON n TO a365t_b; SET ROLE a365t_b; MERGE INTO n USING (VALUES (1)) k(k) ON n.id = k.k WHEN NOT MATCHED THEN DO NOTHING RETURNING n::text; RESET ROLE; GRANT SELECT (id) ON n TO a365t_b; REVOKE SELECT ON n FROM a365t_b; GRANT SELECT (id, x) ON n TO a365t_b; SET ROLE a365t_b; MERGE INTO n USING (VALUES (1)) k(k) ON n.id = k.k WHEN NOT MATCHED THEN DO NOTHING RETURNING n::text; UPDATE n SET x = x RETURNING n::text; RESET ROLE;
CREATE VIEW s5 AS SELECT id, x, ctid AS c FROM t; SET ROLE a365t_a; UPDATE s5 SET x = 1; RESET ROLE; ALTER VIEW s5 OWNER TO a365t_a; SET ROLE a365t_a; UPDATE s5 SET x = 1; UPDATE s5 SET x = x RETURNING id; CREATE VIEW s11 AS SELECT id, x FROM t ORDER BY id, 2; UPDATE s11 SET x = x RETURNING id;
-- The whole row of a view with INSTEAD OF triggers, by columns.
RESET ROLE;
CREATE TABLE b (id int, x int); INSERT INTO b VALUES (1, 1); GRANT ALL ON b TO a365t_a; SET ROLE a365t_a; CREATE FUNCTION it() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN coalesce(NEW, OLD); END'; CREATE VIEW iv AS SELECT id, x FROM b; CREATE TRIGGER t INSTEAD OF INSERT OR UPDATE OR DELETE ON iv FOR EACH ROW EXECUTE FUNCTION it(); CREATE VIEW av AS SELECT id, x FROM b;
GRANT INSERT, UPDATE, DELETE, SELECT (id, x) ON iv, av TO a365t_b; SET ROLE a365t_b; CREATE VIEW o1 AS SELECT id, x, iv AS w FROM iv; CREATE VIEW o2 AS SELECT id, x, av AS w FROM av;
UPDATE iv SET x = 2 RETURNING iv;
UPDATE o1 SET x = 2 RETURNING id;
UPDATE o1 SET x = 2 RETURNING w;
UPDATE o2 SET x = 2 RETURNING id;
UPDATE o2 SET x = 2 RETURNING w;
SELECT iv FROM iv;
SELECT av FROM av;
-- A row lock through a view: UPDATE on what its FROM reads, not on what its sub-selects do.
RESET ROLE; CREATE TABLE c (id int); INSERT INTO c VALUES (1); CREATE TABLE l (id int, x int); INSERT INTO l VALUES (1, 1), (2, 2); GRANT SELECT, UPDATE ON l TO a365t_a; GRANT SELECT ON c TO a365t_a; SET ROLE a365t_a;
CREATE VIEW l1 AS SELECT * FROM l WHERE id IN (SELECT id FROM c); CREATE VIEW l2 AS SELECT l.*, (SELECT max(id) FROM c) m FROM l; CREATE VIEW l3 AS SELECT l.* FROM l, c WHERE l.id = c.id; CREATE VIEW l4 AS WITH q AS (SELECT id FROM c) SELECT l.* FROM l JOIN q USING (id); CREATE VIEW l5 AS SELECT q.* FROM (SELECT * FROM l WHERE EXISTS (SELECT FROM c)) q;
SELECT * FROM l1 FOR SHARE; SELECT * FROM l2 FOR UPDATE; SELECT * FROM l3 FOR SHARE; SELECT * FROM l4 FOR SHARE; SELECT * FROM l5 FOR UPDATE; SELECT * FROM (SELECT * FROM c) q FOR SHARE;
RESET ROLE; SET client_min_messages = warning; DROP SCHEMA a365t CASCADE; DROP ROLE a365t_a, a365t_b;
