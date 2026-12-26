-- Every way to run a function one may not: PUBLIC's EXECUTE revoked, or a built-in it never had (pg_reload_conf, pg_switch_wal); and one the statement's start allowed, run for another role.
CREATE SCHEMA a365c; SET search_path = a365c;
CREATE ROLE ob_r; GRANT ALL ON SCHEMA a365c TO ob_r; CREATE FUNCTION d8(float8, float8) RETURNS float8 LANGUAGE plpgsql IMMUTABLE SECURITY DEFINER AS $$ BEGIN RAISE NOTICE 'diff as %', current_user; RETURN $1 - $2; END $$; CREATE FUNCTION pl(int, int) RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN $1 + $2; END'; CREATE FUNCTION fin(int) RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN $1; END'; CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; CREATE FUNCTION sec(int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'sec ran'; RETURN $1; END $$; CREATE FUNCTION set3() RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'set ran'; RETURN NEXT 1; END $$; CREATE FUNCTION eqi(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 = $2; END'; CREATE PROCEDURE pr(int) LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'pr ran'; END $$;
REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA a365c FROM PUBLIC; REVOKE EXECUTE ON ALL PROCEDURES IN SCHEMA a365c FROM PUBLIC; CREATE TABLE t (a int, b int); GRANT ALL ON t TO ob_r;
SET ROLE ob_r;
CREATE TYPE r1 AS RANGE (SUBTYPE = float8, SUBTYPE_DIFF = d8); CREATE OPERATOR ### (LEFTARG = int, RIGHTARG = int, FUNCTION = pl); CREATE AGGREGATE a1 (int) (SFUNC = pl, STYPE = int); CREATE AGGREGATE a2 (int) (SFUNC = int4pl, STYPE = int, FINALFUNC = fin); CREATE AGGREGATE a3 (int) (SFUNC = int4pl, STYPE = int, MSFUNC = pl, MINVFUNC = pl, MSTYPE = int); CREATE AGGREGATE a4 (int) (SFUNC = int4pl, STYPE = int, COMBINEFUNC = pl); CREATE TABLE mine (a int, b int); CREATE TRIGGER x BEFORE INSERT ON mine FOR EACH ROW EXECUTE FUNCTION tr();
PREPARE q (int) AS SELECT $1; EXECUTE q (sec(1)); EXECUTE q (sec(2) + 1); EXPLAIN EXECUTE q (sec(1)); CREATE TABLE ce AS EXECUTE q (sec(1)); PREPARE q2 (text, text) AS SELECT 1; EXECUTE q2 (pg_switch_wal()::text, 'x'); EXECUTE q2 (pg_stat_reset()::text, 'x'); EXECUTE q2 (pg_reload_conf()::text, 'x'); EXECUTE q2 ('x', pg_backup_start('l')::text); EXECUTE q2 (pg_read_file('x'), 'x'); EXECUTE q2 (pg_ls_dir('.'), 'x'); 
CALL pr(1); DO $$ DECLARE i text; BEGIN i := pg_reload_conf(); END $$; DO $$ BEGIN EXECUTE 'SELECT $1' USING pg_stat_reset(); END $$; DO $$ BEGIN PERFORM pg_sleep(0) WHERE pg_reload_conf(); END $$;
SELECT * FROM set3(); SELECT set3(); SELECT 1 LIMIT sec(1); SELECT * FROM t TABLESAMPLE system (sec(1)); SELECT * FROM t WHERE a = sec(1); VALUES (sec(1)); SELECT count(*) FROM t GROUP BY sec(a); SELECT sum(a) OVER (ORDER BY sec(a)) FROM t;  SELECT * FROM pg_ls_dir('.'); SELECT * FROM pg_show_all_file_settings();   SELECT (SELECT sec(1)); DECLARE c CURSOR FOR SELECT sec(1);
CREATE TABLE pb (a int) PARTITION BY LIST (a); CREATE TABLE pb1 PARTITION OF pb FOR VALUES IN (sec(1)); CREATE TABLE pb2 PARTITION OF pb FOR VALUES IN (length(pg_switch_wal()::text)); CREATE TABLE pc (a int) PARTITION BY RANGE (a); CREATE TABLE pc1 PARTITION OF pc FOR VALUES FROM (sec(1)) TO (10);
COPY t FROM stdin WHERE sec(a) = 1;
1	2
\.
COPY t FROM stdin WHERE pg_reload_conf();
1	2
\.
COPY t (a) FROM stdin WHERE b IS NULL;
1
\.
COPY (SELECT sec(1)) TO stdout; COPY (SELECT pg_reload_conf()) TO stdout; SELECT * FROM t;
CREATE VIEW vw AS SELECT sec(1); SELECT * FROM vw; CREATE MATERIALIZED VIEW mv AS SELECT sec(1); CREATE TABLE ct AS SELECT sec(1);  CREATE FUNCTION wrd(i int DEFAULT sec(1)) RETURNS int LANGUAGE sql AS 'SELECT $1'; SELECT wrd(); CREATE SEQUENCE sq START 1; SELECT setval('sq', sec(1)); LISTEN x; SELECT pg_notify('x', sec(1)::text); INSERT INTO t VALUES (sec(1), 2) RETURNING sec(a); MERGE INTO t USING (VALUES (1)) v (i) ON sec(a) = i WHEN NOT MATCHED THEN DO NOTHING; SELECT * FROM t ORDER BY sec(a); SELECT DISTINCT ON (sec(a)) * FROM t; SELECT max(a) FILTER (WHERE sec(a) = 1) FROM t; SELECT percentile_disc(sec(1)) WITHIN GROUP (ORDER BY a) FROM t;
RESET ROLE;
create function op() returns refcursor language plpgsql security definer as $$ declare c refcursor := 'c1'; begin open c for select bool_and(pg_reload_conf()) from generate_series(1,2); return c; end $$;
create function op2() returns refcursor language plpgsql security definer as $$ declare c refcursor := 'c2'; begin open c for select x, pg_reload_conf() from generate_series(1,3) x; return c; end $$;
create function op3() returns table(a int, b bool) language sql security definer as $$ select x, pg_reload_conf() from generate_series(1,3) x $$;
create function op4() returns setof bool language plpgsql security definer as $$ begin return query select pg_reload_conf() from generate_series(1,2); end $$;
create view vf as select pg_reload_conf() as r; grant select on vf to public;
set role ob_r; begin; select op(); fetch all from c1; commit; begin; select op2(); fetch 1 from c2; fetch all from c2; commit; select * from op3(); select * from op4(); select op4(); select * from op3() limit 1; select * from vf;
begin; declare c cursor for select pg_reload_conf() from generate_series(1,2); rollback; reset role; begin; declare c cursor for select pg_reload_conf() from generate_series(1,2); set local role ob_r; fetch all from c; rollback; begin; declare c cursor for select pg_reload_conf() from generate_series(1,2); fetch 1 from c; set local role ob_r; fetch all from c; rollback;
prepare p as select pg_reload_conf(); execute p; set role ob_r; execute p; reset role; begin; select set_config('role','ob_r',true), pg_reload_conf(); rollback;
grant execute on function pg_reload_conf() to ob_r; set role ob_r; select pg_reload_conf(); reset role; revoke execute on function pg_reload_conf() from ob_r;
RESET ROLE; SET client_min_messages = warning; DROP OWNED BY ob_r; DROP SCHEMA a365c CASCADE; DROP ROLE ob_r; RESET ALL;
