-- A function in FROM that isn't SETOF gives one row, of NULLs where its statement has none: a condition above it leaves that row out, not the other relations.
CREATE SCHEMA a365_fr; SET search_path = a365_fr; CREATE TABLE e(i int); CREATE TABLE lg(n serial, t text); CREATE TABLE d(k int); INSERT INTO d VALUES (1), (2); ANALYZE e, d;
CREATE FUNCTION one(OUT a int, OUT b int) LANGUAGE sql STABLE SECURITY DEFINER AS $$ SELECT i, i FROM e $$; CREATE FUNCTION onev(OUT a int, OUT b int) LANGUAGE sql VOLATILE AS $$ SELECT i, i FROM e $$; CREATE FUNCTION ones() RETURNS int LANGUAGE sql STABLE SECURITY DEFINER AS $$ SELECT i FROM e $$; CREATE FUNCTION w(OUT a int, OUT b int) LANGUAGE plpgsql VOLATILE AS $$ BEGIN INSERT INTO lg(t) VALUES ('w'); a := 1; b := 1; END $$; CREATE FUNCTION ws(OUT a int, OUT b int) LANGUAGE sql VOLATILE AS $$ INSERT INTO lg(t) VALUES ('ws'); SELECT 1, 1 $$; CREATE FUNCTION bad(OUT a int, OUT b int) LANGUAGE sql STABLE SECURITY DEFINER AS $$ SELECT 1 / (count(*) - count(*))::int, 1 FROM d $$; CREATE FUNCTION many() RETURNS SETOF int LANGUAGE sql STABLE SECURITY DEFINER AS $$ SELECT i FROM e $$;
SELECT count(*) FROM one() m JOIN w() n USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m JOIN ws() n USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM onev() m JOIN w() n USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM ones() m JOIN w() n ON n.a = m; SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m, w() n WHERE m.a = n.a; SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m, w() n WHERE m.a > 0; SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m, w() n WHERE m.a > 0 OR m.b > 0; SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m JOIN w() n USING (a) JOIN ws() o USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM many() m JOIN w() n ON n.a = m; SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m LEFT JOIN w() n USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM d LEFT JOIN one() m ON true JOIN w() n USING (a); SELECT t FROM lg ORDER BY n; TRUNCATE lg;
SELECT count(*) FROM one() m JOIN bad() n USING (a); SELECT count(*) FROM many() m JOIN bad() n ON n.a = m; SELECT * FROM one() m WHERE a IS NULL; SELECT * FROM one() m WHERE a > 0; DELETE FROM d WHERE NOT EXISTS (SELECT 1 FROM one() m JOIN bad() n USING (a)); SELECT count(*) FROM d;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*) FROM one() m JOIN w() n USING (a);
SET client_min_messages = error; DROP SCHEMA a365_fr CASCADE;
