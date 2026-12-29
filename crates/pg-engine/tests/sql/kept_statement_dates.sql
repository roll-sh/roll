-- A date in a kept statement is the day it was when the statement was analysed, whatever DateStyle says later.
SET datestyle = 'ISO, MDY';
SET timezone = 'UTC';
CREATE TABLE kept_t (d date);
INSERT INTO kept_t VALUES ('2020-03-04'), ('2020-04-03');
-- (v's DEFAULT is a text that is converted at each call.)
CREATE FUNCTION kept_pl() RETURNS text LANGUAGE plpgsql AS $$ DECLARE v date := '03/04/2020'; w date; n int; BEGIN w := '03/04/2020'; SELECT count(*) INTO n FROM kept_t WHERE d = '03/04/2020'; RETURN to_char(v, 'Mon DD ') || to_char(w, 'Mon DD ') || to_char('03/04/2020'::date, 'Mon DD ') || (SELECT string_agg(to_char(x, 'Mon DD'), ',') FROM unnest('{03/04/2020}'::date[]) x) || ' ' || n; END $$;
CREATE FUNCTION kept_sql(int) RETURNS text LANGUAGE sql VOLATILE AS $$ INSERT INTO kept_t SELECT '03/04/2020' WHERE $1 < 0; SELECT to_char('03/04/2020'::date, 'Mon DD ') || count(*) FROM kept_t WHERE d = '03/04/2020' $$;
CREATE FUNCTION kept_inlined() RETURNS text LANGUAGE sql STABLE AS $$ SELECT to_char('03/04/2020'::date, 'Mon DD') $$;
CREATE FUNCTION kept_dynamic() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN EXECUTE 'SELECT to_char(''03/04/2020''::date, ''Mon DD'')' INTO r; RETURN r; END $$;
PREPARE kept_p AS SELECT to_char('03/04/2020'::date, 'Mon DD') AS one, to_char('03/04/2020 01:00'::timestamptz AT TIME ZONE 'UTC', 'Mon DD HH24') AS two, count(*) FROM kept_t WHERE d = '03/04/2020';
PREPARE kept_q(int) AS SELECT to_char(d, 'Mon DD') FROM kept_t WHERE d BETWEEN '03/04/2020' AND '03/05/2020' AND $1 = 1;
PREPARE kept_i AS SELECT kept_inlined();
SELECT kept_pl(), kept_sql(1), kept_inlined(), kept_dynamic();
SET datestyle = 'ISO, DMY';
SET timezone = 'Asia/Tokyo';
SELECT kept_pl(), kept_sql(1), kept_inlined(), kept_dynamic();
EXECUTE kept_p;
EXECUTE kept_q(1);
-- Also when it is planned again: after DDL on something else, with other settings of the plan cache.
CREATE TABLE kept_other (a int);
SELECT kept_pl(), kept_sql(1), kept_inlined(), kept_dynamic();
EXECUTE kept_p;
SET plan_cache_mode = force_custom_plan;
EXECUTE kept_q(1);
SELECT kept_pl(), kept_sql(1);
SET plan_cache_mode = force_generic_plan;
EXECUTE kept_q(1);
SELECT kept_pl(), kept_sql(1);
RESET plan_cache_mode;
-- It is analysed again, and read as DateStyle says now, once a table of it was changed, ...
ALTER TABLE kept_t ADD COLUMN x int;
SELECT kept_pl(), kept_sql(1);
EXECUTE kept_p;
EXECUTE kept_q(1);
-- ... the search path is another one, ...
SET datestyle = 'ISO, MDY';
EXECUTE kept_p;
CREATE SCHEMA kept_s;
SET search_path = kept_s, public;
EXECUTE kept_p;
SELECT kept_pl(), kept_sql(1);
-- ... or after DISCARD PLANS.
SET datestyle = 'ISO, DMY';
EXECUTE kept_p;
DISCARD PLANS;
EXECUTE kept_p;
EXECUTE kept_q(1);
SELECT kept_pl(), kept_sql(1);
-- An interval's style, a range, a composite, and an enum in the same statement, whose label is renamed.
RESET search_path;
CREATE TYPE kept_e AS ENUM ('old');
CREATE TYPE kept_c AS (d date, i interval);
PREPARE kept_k AS SELECT extract(epoch FROM '-1 2:00:00'::interval) AS i, upper('[2020-01-01,03/04/2020)'::daterange) - '2020-01-01'::date AS r, (('(03/04/2020,-1 2:00:00)'::kept_c).d - '2020-01-01'::date) AS c, 'old'::kept_e AS e;
EXECUTE kept_k;
SET intervalstyle = sql_standard;
SET datestyle = 'ISO, MDY';
ALTER TYPE kept_e RENAME VALUE 'old' TO 'new';
EXECUTE kept_k;
SELECT extract(epoch FROM '-1 2:00:00'::interval);
RESET intervalstyle;
CREATE FUNCTION kept_label() RETURNS kept_e LANGUAGE plpgsql AS $$ BEGIN RETURN 'new'::kept_e; END $$;
SELECT kept_label();
ALTER TYPE kept_e RENAME VALUE 'new' TO 'newer';
EXECUTE kept_k;
SELECT kept_label();
DROP FUNCTION kept_label();
-- A SQL function keeps what its dates said when it first ran, not when a view of it was made or a call of it prepared; one that is inlined, in FROM too, is read each time.
SET datestyle = 'ISO, MDY';
CREATE FUNCTION kept_first(x int) RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT to_char('03/04/2020'::date, 'Mon DD') WHERE x = 1 $$;
CREATE FUNCTION kept_set() RETURNS SETOF text LANGUAGE sql STABLE AS $$ SELECT to_char('03/04/2020'::date, 'Mon DD') $$;
CREATE VIEW kept_view AS SELECT * FROM kept_set(), kept_first(1) f;
PREPARE kept_later AS SELECT kept_first(1);
EXPLAIN (COSTS OFF) SELECT kept_first(1);
SELECT * FROM kept_set();
SET datestyle = 'ISO, DMY';
SELECT kept_first(1);
EXECUTE kept_later;
SELECT * FROM kept_set();
SELECT * FROM kept_view;
DROP VIEW kept_view;
DROP FUNCTION kept_first(int), kept_set();
DEALLOCATE ALL;
DROP FUNCTION kept_pl(), kept_sql(int), kept_inlined(), kept_dynamic();
DROP TABLE kept_t, kept_other;
DROP TYPE kept_c, kept_e;
DROP SCHEMA kept_s;
