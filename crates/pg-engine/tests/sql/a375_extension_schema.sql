-- ALTER EXTENSION ... SET SCHEMA moves the extension's objects, and what uses them follows.
set client_min_messages = warning;
create schema a375es_a;
create schema a375es_b;
create extension hstore schema a375es_a;
create table a375es_u (h a375es_a.hstore default 'x=>1'::a375es_a.hstore, g text generated always as (a375es_a.fetchval(h, 'x')) stored, check (a375es_a.exist(h, 'x')));
insert into a375es_u default values;
create index on a375es_u using gin (h);
create view a375es_v as select h, h operator(a375es_a.->) 'x' as x, a375es_a.akeys(h) as k from a375es_u;
create function a375es_f(a375es_a.hstore) returns text language sql begin atomic select a375es_a.fetchval($1, 'x'); end;
create domain a375es_d as a375es_a.hstore;
-- Members of other kinds, and of a table all that goes with it.
create table a375es_a.t (i serial primary key, h a375es_a.hstore);
create type a375es_a.en as enum ('x');
create collation a375es_a.cl from "C";
create aggregate a375es_a.ag(int) (sfunc = int4pl, stype = int);
create text search dictionary a375es_a.td (template = simple);
create cast (a375es_a.en as int) with inout;
alter extension hstore add table a375es_a.t;
alter extension hstore add sequence a375es_a.t_i_seq;
alter extension hstore add type a375es_a.en;
alter extension hstore add collation a375es_a.cl;
alter extension hstore add aggregate a375es_a.ag(int);
alter extension hstore add text search dictionary a375es_a.td;
alter extension hstore add cast (a375es_a.en as int);
alter extension hstore set schema a375es_b;
select extnamespace::regnamespace from pg_extension where extname = 'hstore';
select (select count(*) from pg_proc where pronamespace = n.oid) > 50 as procs, (select count(*) from pg_operator where oprnamespace = n.oid) > 10 as operators,
  (select string_agg(typname, ' ' order by typname collate "C") from pg_type where typnamespace = n.oid) as types,
  (select string_agg(relname, ' ' order by relname collate "C") from pg_class where relnamespace = n.oid) as relations,
  (select string_agg(opcname, ' ' order by opcname collate "C") from pg_opclass where opcnamespace = n.oid) as opclasses,
  (select count(*) from pg_collation where collnamespace = n.oid) as collations, (select count(*) from pg_ts_dict where dictnamespace = n.oid) as dictionaries
from pg_namespace n where nspname like 'a375es%' order by nspname;
insert into a375es_u (h) values ('x=>2'), (default);
insert into a375es_u (h) values ('y=>2');
select * from a375es_u order by g;
select * from a375es_v order by x;
select a375es_f('x=>7'), 'z=>1'::a375es_d;
select pg_get_viewdef('a375es_v'::regclass);
select pg_get_functiondef('a375es_f'::regproc);
select a375es_a.akeys('x=>1');
-- All of it or nothing.
create type a375es_a.hstore as enum ('mine');
alter extension hstore set schema a375es_a;
drop type a375es_a.hstore;
create type a375es_a._hstore as enum ('mine');
alter extension hstore set schema a375es_a;
drop type a375es_a._hstore;
create function a375es_a.akeys(a375es_b.hstore) returns int language sql as 'select 1';
alter extension hstore set schema a375es_a;
drop function a375es_a.akeys;
create table public.a375es_elsewhere (i int);
alter extension hstore add table public.a375es_elsewhere;
alter extension hstore set schema a375es_a;
alter extension hstore drop table public.a375es_elsewhere;
select distinct n.nspname from pg_depend d join pg_proc p on p.oid = d.objid and d.classid = 'pg_proc'::regclass join pg_namespace n on n.oid = pronamespace
  where refclassid = 'pg_extension'::regclass and refobjid = (select oid from pg_extension where extname = 'hstore');
-- A base type alone, by another name and in another schema: what is made of it follows.
create type a375es_c as (h a375es_b.hstore, hs a375es_b.hstore[]);
create type a375es_r as range (subtype = a375es_b.hstore);
create aggregate a375es_g(a375es_b.hstore) (sfunc = a375es_b.hs_concat, stype = a375es_b.hstore);
create table a375es_w (h a375es_b.hstore, hs a375es_b.hstore[], c a375es_c, r a375es_r, d a375es_d);
insert into a375es_w values ('a=>1', '{b=>2}', row('c=>3', '{d=>4}'), '[a=>1,b=>2]', 'e=>5');
alter type a375es_b.hstore rename to hs;
alter type a375es_b.hs set schema a375es_a;
select typname, typnamespace::regnamespace from pg_type where typname in ('hs', '_hs', 'hstore', '_hstore') order by 1;
select a.attname, format_type(atttypid, atttypmod) from pg_attribute a join pg_class c on c.oid = attrelid where relname in ('a375es_w', 'a375es_c', 'a375es_v', 'a375es_u') and attnum > 0 order by relname, attnum;
select format_type(typbasetype, typtypmod), rngsubtype::regtype, aggtranstype::regtype, proargtypes::regtype[] from pg_type t, pg_range, pg_aggregate a join pg_proc p on p.oid = aggfnoid
  where t.oid = 'a375es_d'::regtype and rngtypid = 'a375es_r'::regtype and aggfnoid = 'a375es_g'::regproc;
select * from a375es_w;
select a375es_g(h), pg_typeof(a375es_g(h)), pg_typeof(array_agg(h)) from a375es_w;
select h + 1 from a375es_w;
select (c).h + 1 from a375es_w;
select lower(r) + 1 from a375es_w;
select a375es_g(h) + 1 from a375es_w;
select k from (select h as k from a375es_w) s where k = 1;
select '{"a=>1"}'::a375es_a.hs[];
set search_path = a375es_a, public;
select h from a375es_w union select 1;
select hs from a375es_w union select 1;
select (c).h from a375es_w union select 1;
select lower(r) from a375es_w union select 1;
select a375es_g(h) from a375es_w union select 1;
select coalesce(d, 1) from a375es_w;
select (row('a=>1', null)::a375es_c).h union select 1;
select lower('[a=>1,b=>2]'::a375es_r) union select 1;
select coalesce('a=>1'::a375es_d, 1);
select h from a375es_v union select 1;
reset search_path;
select pg_get_functiondef('a375es_f'::regproc);
select pg_get_viewdef('a375es_v'::regclass);
insert into a375es_u (h) values ('x=>9');
create type a375es_b.hs as (i int);
alter type a375es_a.hs set schema a375es_b;
drop type a375es_b.hs;
alter extension hstore set schema a375es_a;
alter type a375es_a.hs set schema a375es_b;
alter type a375es_b.hs rename to hstore;
drop table a375es_w;
drop type a375es_c, a375es_r cascade;
drop aggregate a375es_g(a375es_b.hstore);
-- What refuses it.
alter extension hstore set schema a375es_b;
alter extension nosuch set schema a375es_a;
alter extension hstore set schema nosuch;
alter extension hstore set schema pg_temp;
alter extension plpgsql set schema a375es_a;
alter extension hstore add schema a375es_a;
alter extension hstore set schema a375es_a;
alter extension hstore drop schema a375es_a;
create role a375es_other;
grant all on schema a375es_a, a375es_b to a375es_other;
set role a375es_other;
alter extension hstore set schema a375es_a;
reset role;
-- An added row type stays with its table.
create table a375es_b.lone (i int);
alter extension hstore add type a375es_b.lone;
begin;
alter extension hstore set schema a375es_a;
select relnamespace::regnamespace from pg_class where relname = 'lone';
rollback;
select a375es_b.akeys('x=>1');
alter extension hstore drop type a375es_b.lone;
drop extension hstore cascade;
select count(*) from pg_type where typnamespace in ('a375es_a'::regnamespace, 'a375es_b'::regnamespace) and typname like '%hstore';
drop table a375es_u, public.a375es_elsewhere;
drop schema a375es_a, a375es_b cascade;
drop role a375es_other;
