-- An aggregate of a user with the arguments of a built-in: the one whose schema is first in the path.
create schema m; create function m.sfn(text,text,text) returns text language sql immutable as $$ select 'mine' $$; create aggregate m.string_agg(text,text) (sfunc = m.sfn, stype = text);
create function m.s1(text, varchar) returns text language sql immutable as $$ select 'mine1' $$; create aggregate m.max(varchar) (sfunc = m.s1, stype = text); create table t(a text, v varchar, n int); insert into t values ('x','y',1);
set search_path = m, pg_catalog, public; select string_agg(a, ',') from t; select string_agg(a, a) from t; select string_agg(v, ',') from t; select string_agg('a', ',') from t; select max(v) from t; select max(a) from t; select max(n) from t; select max('q') from t;
set search_path = pg_catalog, m, public; select string_agg(a, ',') from t; select string_agg(a, a) from t; select max(v) from t; select max('q') from t;
set search_path = m, public; select string_agg(a, ',') from t; select m.string_agg(a, ',') from t; select pg_catalog.string_agg(a, ',') from t; select max(v) from t; select max(a) from t;
