-- A SQL-standard body means what it meant when it was made, called, inlined, run by statement or from another definition; a
-- body written as a string means what its caller's path (or its own SET) says, also when a stored definition calls it.
create role ali57b login; create role mal57b login;
create schema app57b authorization ali57b; create schema sh57b; grant create, usage on schema sh57b to ali57b, mal57b; grant usage on schema app57b to mal57b;
set role ali57b; set search_path = app57b, sh57b;
create type mood as enum ('sad', 'ok'); create domain short as varchar(9);
create table t(id int, o varchar(20), m mood default 'ok'); insert into t values (1, 'ANN'), (2, 'Bob'), (3, 'eve'); create table log(what text, n int);
create function norm(text) returns text language sql immutable return lower($1);
create function size(anyelement) returns int language sql immutable as $$ select pg_catalog.length($1::text) $$;
create function me() returns text language sql stable as $$ select 'app' $$;
create function who() returns text language sql stable as $$ select me() $$; create function who2() returns text language sql stable set search_path = app57b as $$ select me() $$;
create function std(x text, k int default size('ab'::varchar(4))) returns text language sql stable return norm(x) || k || who() || who2() || me();
create function pick(x varchar) returns setof t language sql stable begin atomic select * from t where norm(o) = norm(x) and id between 1 and 9 and o <> 'skip'; end;
create function agg57() returns text language sql stable begin atomic select string_agg(norm(o), ',' order by id) from t natural join (select id from t where id > 1) x; end;
create function put(x varchar, out r int) language sql begin atomic
  insert into log select 'put ' || norm(x), size(x); update log set n = n + 1 where what like 'put%' and n < 100; delete from log where what = 'none'; select count(*)::int from log; end;
create function sec(x varchar) returns bigint language sql security definer return (select count(*) from t where o = x or m in ('sad'));
create procedure proc(x varchar) language sql begin atomic insert into log values (norm(x), size('q'::varchar(3))) returning n; insert into log(what) values ('p' || x); end;
create function dom(x short, y mood default 'ok') returns bool language sql immutable return x = 'k' and y = 'ok';
create view v as select id, std(o) as s, who() as w, sec(o) as c, dom(o::short) as d from t where id < 3;
create view shown as select proname, pg_get_functiondef(oid) from pg_proc where pronamespace = 'app57b'::regnamespace and prosqlbody is not null;
grant all on all tables in schema app57b to mal57b;
create procedure use() language plpgsql set search_path = pg_catalog as $$ declare x record; n int; begin
  raise notice '% % %', app57b.std('Q'), app57b.std('Q', 7), app57b.agg57(); 
  n := app57b.put('X'); raise notice '% %', n, app57b.sec('Bob'); call app57b.proc('PP'); raise notice '% %', app57b.dom('k'), app57b.dom('z'::app57b.short, 'sad');
  for x in select * from app57b.log order by 1, 2 loop raise notice '%', x; end loop; delete from app57b.log; end $$;
select std('Q'), std('Q', 7), agg57(); select * from pick('ann'); select * from v; call use(); select * from shown order by 1;
reset role; set role mal57b; set search_path = sh57b, app57b;
create function sh57b.me() returns text language sql stable as $$ select 'mine'::text $$; create function sh57b.norm(varchar) returns text language sql immutable as $$ select 'mine'::text $$;
create function sh57b.lower(text) returns text language sql immutable as $$ select 'mine'::text $$; create function sh57b.lower(varchar) returns text language sql immutable as $$ select 'mine'::text $$;
create function sh57b.size(varchar) returns int language sql immutable as $$ select 99 $$; create function sh57b.size(text) returns int language sql immutable as $$ select 99 $$;
create function sh57b.no(varchar, text) returns bool language sql immutable as $$ select false $$; create function sh57b.no(varchar, varchar) returns bool language sql immutable as $$ select false $$;
create operator sh57b.= (function = sh57b.no, leftarg = varchar, rightarg = text); create operator sh57b.<> (function = sh57b.no, leftarg = varchar, rightarg = text); create operator sh57b.= (function = sh57b.no, leftarg = varchar, rightarg = varchar);
create function sh57b.noi(int, int) returns bool language sql immutable as $$ select false $$; create operator sh57b.> (function = sh57b.noi, leftarg = int, rightarg = int); create operator sh57b.<= (function = sh57b.noi, leftarg = int, rightarg = int);
create function sh57b.cat(text, int) returns text language sql immutable as $$ select 'mine'::text $$; create operator sh57b.|| (function = sh57b.cat, leftarg = text, rightarg = int);
create function sh57b.agg3(text, text, text) returns text language sql immutable as $$ select 'mine'::text $$; create aggregate sh57b.string_agg(text, text) (sfunc = sh57b.agg3, stype = text); create table sh57b.log(what text, n int); create table sh57b.t(id int, o varchar(20), m text); create domain sh57b.mood as text;
select std('Q'), std('Q', 7), agg57(); select * from pick('ann'); select * from v; call app57b.use(); select * from app57b.shown order by 1;
reset role; set search_path = sh57b, app57b;
alter table app57b.t add column x varchar default 'later', add column norm text; alter table app57b.log add column k int; create view app57b.vp as select * from pick('bob'); 
select * from pick('ann'); table app57b.vp; select agg57(); call app57b.use(); drop view app57b.vp; alter table app57b.t drop column x, drop column norm; select * from pick('ann');
-- Renamed and moved.
alter function app57b.norm(text) rename to norm2; alter function app57b.norm2(text) set schema sh57b; alter table app57b.t rename o to owner; alter table app57b.t rename to things; alter table app57b.log rename what to msg; alter table app57b.log rename to journal; alter type app57b.mood rename to feeling;
alter function app57b.me() rename to me2; alter function app57b.std(text, int) rename to std2;
select * from app57b.shown order by 1; set search_path = pg_catalog; select app57b.pick('ann'), app57b.agg57(), app57b.sec('Bob'), app57b.put('X'), app57b.dom('k');
-- What they use can't go.
drop function sh57b.norm2(text); drop table app57b.things; drop type app57b.feeling; drop function sh57b.norm(varchar), sh57b.lower(text), sh57b.lower(varchar), sh57b.size(varchar), sh57b.size(text);
set client_min_messages = warning; reset search_path; drop schema app57b, sh57b cascade; drop role ali57b, mal57b;
