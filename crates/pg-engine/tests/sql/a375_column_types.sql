-- The type of a column by its name, of any relation that has columns: in a declaration and in a function's signature
create schema a375ct; set search_path = a375ct; set client_min_messages = warning;
create domain d as int check (value > 0); create table t (i int, v varchar(3), n numeric(5,2), x d, a d[], "Mixed" date); insert into t values (1, 'abc', 1.25, 2, '{3}', '2020-01-01');
create view w as select i, v, n, x, a, "Mixed", i::text as s from t; create materialized view m as select * from t; create sequence sq; create type co as (f int, g text, h d, k d[]); create index ix on t (i);
create function ty(text) returns text language plpgsql as $$ declare r text; begin execute format('create or replace function pg_temp.p() returns text language plpgsql as ''declare r %s; begin return pg_typeof(r); end''', $1); execute 'select pg_temp.p()' into r; return r; exception when others then return sqlstate || ' ' || sqlerrm; end $$;
select c, ty(c || '%type') from unnest(array['w.i', 'w.v', 'w.n', 'w.x', 'w.a', 'w.s', 'w."Mixed"', 'm.x', 'm.v', 'a375ct.w.i', 'sq.last_value', 'sq.is_called', 'co.f', 'co.g', 'co.h', 'co.k', 'pg_class.relname', 'w.nope', 'co.nope', 'sq.nope', 'nope.i']) c;
select c, ty(c || '%rowtype') from unnest(array['t', 'w', 'm', 'co', 'a375ct.co', 'sq', 'ix', 'nope']) c;
create function f1(w.i%type, w.v%type, w.x%type, w.a%type, m.n%type, co.g%type, co.h%type, sq.last_value%type) returns w.s%type language sql as $$ select $1::text $$; select oidvectortypes(proargtypes), prorettype::regtype from pg_proc where proname = 'f1' and pronamespace = 'a375ct'::regnamespace;
create function f2(w.nope%type) returns int language sql as 'select 1'; create function f3(nope.i%type) returns int language sql as 'select 1';
-- a domain is checked, a length kept
do $$ declare r w.x%type; begin r := -1; end $$; do $$ declare r co.h%type; begin r := -1; end $$; do $$ declare r m.a%type; begin r := array[0 - 1]; end $$; do $$ declare r w.v%type; begin r := 'abcdef'; end $$;
create function f4() returns text language plpgsql as $$ declare r co%rowtype; s w%rowtype; begin r := (7, 'x', 1, null); select * into s from w; return r.f || r.g || s.v || s.n; end $$; select f4();
-- the first of the search path is meant, whatever kind of one it is
create schema a375cu; create type a375cu.t as (i text); set search_path = a375cu, a375ct; select a375ct.ty('t.i%type'), a375ct.ty('a375ct.t.i%type'), a375ct.ty('t.v%type');
reset search_path; drop schema a375cu, a375ct cascade;
