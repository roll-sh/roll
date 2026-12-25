-- What the queries of automatically updatable views need, whatever is written through them: every relation as the view's
-- owner (the caller with security_invoker), as rewriteTargetView leaves them in the statement.
CREATE ROLE a365p_a; CREATE ROLE a365p_b;
CREATE SCHEMA a365v AUTHORIZATION a365p_a; CREATE SCHEMA a365x; SET search_path = a365x; GRANT ALL ON SCHEMA a365x TO a365p_a, a365p_b; GRANT ALL ON SCHEMA a365v TO a365p_b;
CREATE TABLE pub (id int PRIMARY KEY, b int); INSERT INTO pub VALUES (1,1),(2,2); GRANT ALL ON pub TO PUBLIC;
CREATE TABLE secret (k int, w int); INSERT INTO secret VALUES (1,11),(2,22);
CREATE FUNCTION hushv(int) RETURNS int LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN $1 + 100; END'; REVOKE ALL ON FUNCTION hushv FROM PUBLIC;
SET ROLE a365p_a;
CREATE VIEW a365v.vj AS SELECT id, b, (SELECT w FROM secret WHERE k = pub.b) w FROM pub;
CREATE VIEW a365v.vf AS SELECT id, b, hushv(b) h FROM pub;
CREATE VIEW a365v.vw AS SELECT id, b FROM pub WHERE EXISTS (SELECT FROM secret WHERE k = b);
CREATE VIEW a365v.vc AS SELECT id, b FROM pub WHERE EXISTS (SELECT FROM secret WHERE k = b) WITH CHECK OPTION;
CREATE VIEW a365v.vfw AS SELECT id, b FROM pub WHERE hushv(b) > 0;
CREATE VIEW a365v.v2 AS SELECT id, b, w AS ww, 1 AS one FROM a365v.vj;
CREATE VIEW a365v.v3 AS SELECT id, b, ww + 1 AS w3 FROM a365v.v2;
CREATE VIEW a365v.v4 AS SELECT id, b FROM a365v.vw WHERE b > 0;
CREATE VIEW a365v.vi WITH (security_invoker) AS SELECT id, b, (SELECT w FROM secret WHERE k = pub.b) w FROM pub;
CREATE VIEW a365v.vq AS SELECT id, b FROM pub WHERE id IN (SELECT k FROM secret);
GRANT ALL ON ALL TABLES IN SCHEMA a365v TO a365p_b;
-- An output with a sub-select: read by RETURNING, WHERE, SET, EXCLUDED and MERGE it needs SELECT as the view's owner, not read it needs nothing.
UPDATE a365v.vj SET id = id RETURNING w;
UPDATE a365v.vj SET id = id RETURNING id;
UPDATE a365v.vj SET id = id RETURNING *;
UPDATE a365v.vj SET id = id RETURNING vj;
UPDATE a365v.vj SET id = id RETURNING old.w, new.w;
UPDATE a365v.vj SET id = id WHERE w = 11;
UPDATE a365v.vj SET b = w;
DELETE FROM a365v.vj WHERE id = 77;
DELETE FROM a365v.vj WHERE id = 77 AND w = 1;
INSERT INTO a365v.vj (id, b) VALUES (3, 3);
INSERT INTO a365v.vj (id, b) VALUES (4, 1) RETURNING w;
INSERT INTO a365v.vj (id, b) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET b = excluded.w;
INSERT INTO a365v.vj (id, b) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET b = vj.w;
INSERT INTO a365v.vj (id, b) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET b = 1;
MERGE INTO a365v.vj USING (VALUES (1)) s(k) ON vj.id = s.k WHEN MATCHED THEN UPDATE SET b = 1;
MERGE INTO a365v.vj USING (VALUES (1)) s(k) ON vj.id = s.k WHEN MATCHED THEN UPDATE SET b = 1 RETURNING w;
MERGE INTO a365v.vj USING (VALUES (1)) s(k) ON vj.w = s.k WHEN MATCHED THEN DELETE;
WITH x AS (UPDATE a365v.vj SET id = id RETURNING w) SELECT * FROM x;
EXPLAIN (COSTS OFF) UPDATE a365v.vj SET id = id RETURNING w;
-- An output and a WHERE that call a function: EXECUTE, as the caller.
UPDATE a365v.vf SET id = id RETURNING h;
UPDATE a365v.vf SET id = id RETURNING id;
UPDATE a365v.vfw SET id = id;
INSERT INTO a365v.vfw VALUES (10, 10);
-- A sub-select in the view's WHERE: for what the WHERE is added to, for an INSERT only with a check option.
UPDATE a365v.vw SET b = b;
DELETE FROM a365v.vw WHERE id = 77;
INSERT INTO a365v.vw VALUES (5, 1);
MERGE INTO a365v.vw USING (VALUES (1)) s(k) ON vw.id = s.k WHEN MATCHED THEN UPDATE SET b = 1;
MERGE INTO a365v.vw USING (VALUES (1)) s(k) ON vw.id = s.k WHEN NOT MATCHED THEN INSERT VALUES (6, 1);
INSERT INTO a365v.vw VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET b = 1;
INSERT INTO a365v.vw VALUES (1, 1) ON CONFLICT DO NOTHING;
UPDATE a365v.vc SET b = 1;
INSERT INTO a365v.vc VALUES (7, 1);
INSERT INTO a365v.vc VALUES (1, 1) ON CONFLICT DO NOTHING;
UPDATE a365v.vq SET b = b;
UPDATE a365v.v4 SET b = b;
INSERT INTO a365v.v4 VALUES (8, 1);
-- Views over views: only what is read through all of them.
UPDATE a365v.v2 SET id = id RETURNING id;
UPDATE a365v.v2 SET id = id RETURNING one;
UPDATE a365v.v2 SET id = id RETURNING ww;
UPDATE a365v.v3 SET id = id RETURNING id;
UPDATE a365v.v3 SET id = id RETURNING w3;
-- The caller may, the owner not; security_invoker the other way round.
RESET ROLE; GRANT SELECT ON secret TO a365p_b; GRANT EXECUTE ON FUNCTION hushv TO a365p_b; SET ROLE a365p_b;
UPDATE a365v.vj SET id = id RETURNING w;
UPDATE a365v.vi SET id = id RETURNING w;
UPDATE a365v.vf SET id = id RETURNING h;
UPDATE a365v.vw SET b = b;
SET ROLE a365p_a; UPDATE a365v.vi SET id = id RETURNING w;
-- The owner may, the caller not; a kept plan asks again.
RESET ROLE; REVOKE ALL ON secret FROM a365p_b; REVOKE ALL ON FUNCTION hushv FROM a365p_b; GRANT SELECT ON secret TO a365p_a; GRANT EXECUTE ON FUNCTION hushv TO a365p_a; SET ROLE a365p_b;
UPDATE a365v.vj SET id = id WHERE id < 3 RETURNING w;
UPDATE a365v.vi SET id = id WHERE id < 3 RETURNING w;
UPDATE a365v.vf SET id = id WHERE id < 3 RETURNING h;
UPDATE a365v.vw SET b = b WHERE id < 3;
UPDATE a365v.v3 SET b = b WHERE id < 3 RETURNING w3;
PREPARE p AS UPDATE a365v.vj SET id = id WHERE id < 3 RETURNING w; EXECUTE p;
RESET ROLE; REVOKE SELECT ON secret FROM a365p_a; SET ROLE a365p_b; EXECUTE p;
-- Column privileges.
RESET ROLE; GRANT SELECT (k) ON secret TO a365p_a; SET ROLE a365p_b;
UPDATE a365v.vw SET b = b WHERE id < 3;
UPDATE a365v.vj SET b = b WHERE id < 3 RETURNING w;
RESET ROLE;
SET search_path = public; DROP SCHEMA a365x, a365v CASCADE; DROP ROLE a365p_a, a365p_b;
