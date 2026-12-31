-- An aggregate of a user with the arguments of a built-in: the one whose schema is first in the path.
create schema m; create function m.sfn(text,text,text) returns text language sql immutable as $$ select 'mine' $$; create aggregate m.string_agg(text,text) (sfunc = m.sfn, stype = text);
create function m.s1(text, varchar) returns text language sql immutable as $$ select 'mine1' $$; create aggregate m.max(varchar) (sfunc = m.s1, stype = text); create table t(a text, v varchar, n int); insert into t values ('x','y',1);
set search_path = m, pg_catalog, public; select string_agg(a, ',') from t; select string_agg(a, a) from t; select string_agg(v, ',') from t; select string_agg('a', ',') from t; select max(v) from t; select max(a) from t; select max(n) from t; select max('q') from t;
set search_path = pg_catalog, m, public; select string_agg(a, ',') from t; select string_agg(a, a) from t; select max(v) from t; select max('q') from t;
set search_path = m, public; select string_agg(a, ',') from t; select m.string_agg(a, ',') from t; select pg_catalog.string_agg(a, ',') from t; select max(v) from t; select max(a) from t;
-- a user's ordered-set aggregates made of a built-in one's functions
create schema a367_osa;
create aggregate a367_osa.pct(float8 order by int) (sfunc = ordered_set_transition, stype = internal, finalfunc = percentile_disc_final, finalfunc_extra);
create aggregate a367_osa.rk(variadic "any" order by variadic "any") (sfunc = ordered_set_transition_multi, stype = internal, finalfunc = rank_final, finalfunc_extra, hypothetical);
create table a367_osa.t (id int, v int); insert into a367_osa.t values (1, 1), (2, 5), (3, 9);
create view a367_osv as select a367_osa.pct(0.5) within group (order by v) as p, a367_osa.rk(3) within group (order by v) as r, percentile_disc(0.5) within group (order by v) as b from a367_osa.t;
create function a367_osb() returns int begin atomic; select a367_osa.pct(0.5) within group (order by v) from a367_osa.t; end;
select pg_get_viewdef('a367_osv'::regclass), pg_get_functiondef('a367_osb'::regproc); select *, a367_osb() from a367_osv;
alter schema a367_osa rename to a367_osz; alter aggregate a367_osz.pct(float8 order by int) rename to q; alter aggregate a367_osz.rk(variadic "any" order by variadic "any") set schema public;
select pg_get_viewdef('a367_osv'::regclass); select *, a367_osb() from a367_osv;
drop aggregate a367_osz.q(float8 order by int); drop aggregate rk(variadic "any" order by variadic "any");
drop schema a367_osz cascade; drop aggregate rk(variadic "any" order by variadic "any");
