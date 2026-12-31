-- An element or a field written through a view keeps the rest of the column's own value, whatever the order of the view's columns.
CREATE SCHEMA a365_ve; SET search_path = a365_ve;
CREATE TABLE t(a int[], b int[], c int DEFAULT 1); INSERT INTO t VALUES ('{1,2}','{8,9}'); CREATE VIEW v AS SELECT b, a FROM t; UPDATE v SET a[1] = 100; SELECT * FROM t; UPDATE v SET b[2] = 7, a[2] = b[1]; SELECT * FROM t;
CREATE TYPE p AS (x int, y int); CREATE TABLE q(k int PRIMARY KEY, m p, n p, z int[]); INSERT INTO q VALUES (1, '(1,2)', '(3,4)', '{5,6}'); CREATE VIEW w AS SELECT n, z, k, m FROM q; UPDATE w SET m.x = 10; SELECT * FROM q; UPDATE w SET n.y = 20 WHERE k = 1; SELECT * FROM q; UPDATE w SET z[1] = 50, m.y = 60; SELECT * FROM q;
CREATE VIEW ww AS SELECT m, k, n, z FROM w; UPDATE ww SET n.x = 30; SELECT * FROM q; INSERT INTO w(k, m) VALUES (1, '(0,0)') ON CONFLICT (k) DO UPDATE SET m.x = 11, z[2] = 12; SELECT * FROM q; INSERT INTO ww(k) VALUES (1) ON CONFLICT (k) DO UPDATE SET n.y = 13; SELECT * FROM q;
MERGE INTO w USING (VALUES (1)) s(i) ON w.k = s.i WHEN MATCHED THEN UPDATE SET n.x = 14, z[1] = 15; SELECT * FROM q; MERGE INTO ww USING (VALUES (1)) s(i) ON ww.k = s.i WHEN MATCHED THEN UPDATE SET m.y = 16; SELECT * FROM q;
CREATE VIEW o AS SELECT z, k FROM q; UPDATE o SET z[3] = 17 FROM t WHERE o.k = t.c; SELECT * FROM q; UPDATE o SET z[1:2] = '{1,2}'; SELECT * FROM q; CREATE VIEW ten AS SELECT z AS m, m AS n, n AS z, k FROM q; UPDATE ten SET m[1] = 9, n.x = 8, z.y = 7; SELECT * FROM q;
CREATE VIEW less AS SELECT z FROM q; UPDATE less SET z[2] = 3; SELECT * FROM q; WITH u AS (UPDATE ten SET n.y = 1 RETURNING *) SELECT * FROM u;
SET client_min_messages = error; DROP SCHEMA a365_ve CASCADE;
