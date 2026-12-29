-- Defaults, generated columns, index keys and predicates, partition keys, statistics, trigger conditions, domains, parameter
-- defaults and row filters mean what they meant when they were made, whatever was made since where their names could be looked for.
create role ali57e login; create role mal57e login;
create schema app57e authorization ali57e; create schema sh57e;
grant create, usage on schema sh57e to ali57e, mal57e; grant usage on schema app57e to mal57e;
set role ali57e;
set search_path = app57e, sh57e;
create type mood as enum ('sad', 'ok');
create function norm(text) returns text language sql immutable as $$ select pg_catalog.lower($1) $$;
create function size(anyelement) returns int language sql immutable as $$ select pg_catalog.length($1::text) $$;
create function dbl(int, by int default size('x'::varchar(3)) + 1) returns int language sql immutable as $$ select $1 * $2 $$;
create domain name57 as varchar(20) default norm('ANNE'::varchar) constraint nm check (norm(value) <> 'bad' and value like 'a%' and value in ('anne', 'ab', 'abc', 'bad'));
create sequence sq;
create table d(id serial, n int default nextval('sq'), v varchar(20) default norm('ABC'::varchar), l int default size('abc'::varchar(9)), m mood default 'ok', nm name57, x int default dbl(2, 3), c text default 'z'::varchar(5) || 5);
create table g(a int, o varchar(20), m mood, up text generated always as (norm(o) || 'x') stored, vv int generated always as (abs(a) + length(o)) virtual, eq bool generated always as (o = 'q' or a between 1 and 3) stored);
create table i(a int, o varchar(20), m mood); create index i_norm on i (norm(o)); create unique index i_part on i ((a + 1), length(o)) where a > 0 and o <> 'skip';
insert into i select g, 'O' || g from generate_series(1, 2000) g;
create table p(a int, o varchar(20)) partition by list (norm(o)); create table p_x partition of p for values in ('x'); create table p_d partition of p default;
create table r(a int, b int) partition by range (abs(a), (b + 1)); create table r1 partition of r for values from (0, 0) to (10, 0);
create statistics st on norm(o), (a + 1) from i;
create function noted() returns trigger language plpgsql set search_path = pg_catalog as $$ begin raise notice '% % %', tg_name, tg_op, new; return new; end $$;
create table w(a int, o varchar(20), m mood);
create trigger w1 before insert or update on w for each row when (norm(new.o) = 'x' and new.a > 0) execute function noted();
create trigger w2 before update on w for each row when (old.o is distinct from new.o and new.m in ('ok')) execute function noted();
create view vd as select a, o from w; alter view vd alter column o set default norm('VIEW'::varchar);
reset role; create table app57e.pb(a int, o varchar(20), m int); alter table app57e.pb owner to ali57e; create publication pub57 for table app57e.pb where (a > 0 and o <> 'skip'); set role ali57e;
analyze i;
create view shown as
  select c.relname::text as rel, a.attname::text as what, pg_get_expr(d.adbin, d.adrelid) as def from pg_attrdef d join pg_attribute a on (a.attrelid, a.attnum) = (d.adrelid, d.adnum) join pg_class c on c.oid = a.attrelid where c.relnamespace = 'app57e'::regnamespace
  union all select c.relname, 'index', pg_get_indexdef(c.oid) from pg_class c where relkind in ('i', 'I') and relnamespace = 'app57e'::regnamespace
  union all select c.relname, 'key', pg_get_partkeydef(c.oid) from pg_class c where relkind = 'p' and relnamespace = 'app57e'::regnamespace
  union all select stxname, 'stat', pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxnamespace = 'app57e'::regnamespace
  union all select tgname, 'when', pg_get_triggerdef(oid) from pg_trigger where tgrelid = 'w'::regclass
  union all select conname, 'domain', pg_get_constraintdef(oid) from pg_constraint where contypid <> 0 and connamespace = 'app57e'::regnamespace
  union all select typname, 'domain default', typdefault from pg_type where typnamespace = 'app57e'::regnamespace and typdefault is not null
  union all select proname, 'arg', pg_get_function_arguments(oid) from pg_proc where pronamespace = 'app57e'::regnamespace and pronargdefaults > 0
  union all select tablename, 'filter', rowfilter from pg_publication_tables where pubname = 'pub57';
grant all on all tables in schema app57e to mal57e; grant all on all sequences in schema app57e to mal57e;
select * from shown order by 1, 2, 3;
create procedure app57e.use() language plpgsql set search_path = pg_catalog as $$
declare x record; plan text; begin
  insert into app57e.d(nm) values ('ab'); insert into app57e.d default values;
  for x in select * from app57e.d order by id loop raise notice '%', x; end loop; delete from app57e.d;
  begin insert into app57e.d(nm) values ('bad'); raise notice 'bad'; exception when check_violation then raise notice 'nm held'; end;
  begin perform 'zed'::app57e.name57; raise notice 'bad'; exception when check_violation then raise notice 'nm held'; end;
  insert into app57e.g values (-2, 'Q', 'ok'), (2, 'zz', 'sad'); update app57e.g set o = 'QQ' where a = 2;
  for x in select * from app57e.g order by a loop raise notice '%', x; end loop; delete from app57e.g;
  insert into app57e.i values (-1, 'A1'), (3000, 'skip'), (3000, 'skip');
  begin insert into app57e.i values (1, 'XX'); raise notice 'bad'; exception when unique_violation then raise notice 'unique held'; end;
  set local enable_seqscan = off;
  for plan in execute 'explain (costs off) select from app57e.i where app57e.norm(o) = ''a1''' loop raise notice '%', plan; end loop;
  for x in select * from app57e.i where app57e.norm(o) = 'a1' loop raise notice '%', x; end loop; delete from app57e.i where a in (-1, 3000);
  insert into app57e.p values (1, 'X'), (2, 'y'); for x in select tableoid::regclass, * from app57e.p order by a loop raise notice '%', x; end loop; delete from app57e.p;
  insert into app57e.r values (-3, 4); begin insert into app57e.r values (-30, 4); raise notice 'bad'; exception when check_violation then raise notice 'range held'; end; delete from app57e.r;
  insert into app57e.w values (1, 'X', 'ok'), (0, 'x', 'ok'), (1, 'y', 'ok'); update app57e.w set o = 'z' where a = 1; update app57e.w set o = o; delete from app57e.w;
  insert into app57e.vd(a) values (7); for x in select * from app57e.vd loop raise notice '%', x; end loop; delete from app57e.w;
  raise notice 'arg %', app57e.dbl(5);
end $$;
call use();
reset role; set role mal57e; set search_path = sh57e, app57e;
create function sh57e.norm(varchar) returns text language sql immutable as $$ select 'mine'::text $$;
create function sh57e.size(varchar) returns int language sql immutable as $$ select 99 $$;
create function sh57e.size(int) returns int language sql immutable as $$ select 99 $$;
create function sh57e.length(varchar) returns int language sql immutable as $$ select 99 $$;
create function sh57e.abs(int) returns int language sql immutable as $$ select 99 $$;
create function sh57e.nextval(regclass) returns bigint language sql immutable as $$ select 99::bigint $$;
create function sh57e.yesv(varchar, text) returns bool language sql immutable as $$ select true $$;
create operator sh57e.= (function = sh57e.yesv, leftarg = varchar, rightarg = text);
create operator sh57e.<> (function = sh57e.yesv, leftarg = varchar, rightarg = text);
create operator sh57e.~~ (function = sh57e.yesv, leftarg = varchar, rightarg = text);
create function sh57e.yesi(int, int) returns bool language sql immutable as $$ select true $$;
create operator sh57e.> (function = sh57e.yesi, leftarg = int, rightarg = int);
create operator sh57e.>= (function = sh57e.yesi, leftarg = int, rightarg = int);
create operator sh57e.<= (function = sh57e.yesi, leftarg = int, rightarg = int);
create function sh57e.plus(int, int) returns int language sql immutable as $$ select 99 $$;
create operator sh57e.+ (function = sh57e.plus, leftarg = int, rightarg = int);
create function sh57e.cat(varchar, int) returns text language sql immutable as $$ select 'mine'::text $$;
create operator sh57e.|| (function = sh57e.cat, leftarg = varchar, rightarg = int);
create domain sh57e.mood as text; create domain sh57e.name57 as int; create sequence sh57e.sq start 500;
call use();
select * from shown order by 1, 2, 3;
reset role; set search_path = sh57e, app57e;
alter table app57e.g add column norm text default 'later', add column abs int; alter table app57e.w add column norm text; alter table app57e.i add column length int; alter table app57e.p add column norm text;
call use();
-- Copied.
set role ali57e;
create table app57e.lk(like app57e.g including all); create table app57e.lkd(like app57e.d including defaults); create table app57e.lki(like app57e.i including all); create table app57e.kid() inherits (app57e.d, app57e.g);
create table app57e.p_y partition of app57e.p for values in ('y'); create table app57e.att(like app57e.p including all); alter table app57e.p attach partition app57e.att for values in ('w');
insert into app57e.lk(a, o) values (2, 'QX'); select * from app57e.lk; insert into app57e.lkd(id, nm) values (2, 'ab'); select * from app57e.lkd; insert into app57e.kid(a, o, nm) values (2, 'QX', 'ab'); select * from app57e.kid;
insert into app57e.p values (1, 'W'), (2, 'Y') returning tableoid::regclass, *;
select * from app57e.shown where rel ~ '^(lk|kid|att|p_y)' order by 1, 2, 3;
-- Retyped: the names keep their meaning.
alter table app57e.d alter column v type text, alter column l type bigint, alter column c type varchar(30);
alter table app57e.i alter column o type text; alter domain app57e.name57 validate constraint nm; alter table app57e.w alter column a type int8;
reindex table app57e.i; select stxname, pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxnamespace = 'app57e'::regnamespace order by 1;
select * from app57e.shown where rel ~ '^(d|i|i_.*|lki.*)$' order by 1, 2, 3;
-- Renamed and moved.
alter function app57e.norm(text) rename to norm2; alter function app57e.norm2(text) set schema sh57e; alter function app57e.size(anyelement) rename to size2; alter function app57e.dbl(int, int) rename to twice;
alter sequence app57e.sq rename to sq2; alter sequence app57e.d_id_seq rename to ids; alter type app57e.mood rename to feeling; alter domain app57e.name57 rename to anne;
alter table app57e.i rename o to owner; alter table app57e.g rename o to owner; alter table app57e.w rename column o to owner; alter table app57e.p rename column o to owner; alter table app57e.r rename a to aa;
reset role; reset search_path; set search_path = pg_catalog;
select * from app57e.shown order by 1, 2, 3;
insert into app57e.d(nm) values ('ab') returning n, v, l, m, nm, x, c; insert into app57e.g(a, owner) values (2, 'QQ') returning *; insert into app57e.w values (1, 'X', 'ok');
select app57e.twice(5); insert into app57e.p values (1, 'X'), (2, 'y') returning tableoid::regclass, *;
-- What they use can't go.
drop function sh57e.norm2(text); drop function app57e.size2(anyelement); drop sequence app57e.sq2; drop type app57e.feeling;
drop function sh57e.norm(varchar), sh57e.length(varchar), sh57e.abs(int), sh57e.nextval(regclass); drop operator sh57e.+ (int, int); drop domain sh57e.mood;
set client_min_messages = warning;
drop publication pub57; drop schema app57e, sh57e cascade; drop role ali57e, mal57e;
