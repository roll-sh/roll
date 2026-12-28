-- Two schemas' collations of one name are two, and one that is renamed or moved stays itself, wherever it is kept.
create schema a57c; create schema b57c;
create collation a57c.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create collation b57c.ci (provider = icu, locale = 'und', deterministic = true);
set search_path = b57c, a57c, public;
create domain b57c.db as text collate ci;
create domain a57c.da as text collate a57c.ci;
create type a57c.ra as range (subtype = text, collation = a57c.ci);
create type a57c.co as (x text collate a57c.ci, y text collate ci);
create table b57c.t(id int, a text collate a57c.ci, b text collate ci, da a57c.da, db b57c.db, check (a <> 'BAD'), check (b <> 'BAD'));
create index t_ab on b57c.t (a, b, (a collate ci), (b collate a57c.ci));
create unique index t_u on b57c.t (id, a);
create table b57c.p(k text collate a57c.ci) partition by list (k collate "C");
create table b57c.p2(k text) partition by range (k collate ci, (k || '') collate a57c.ci);
create view b57c.v as select id, a, b, b collate a57c.ci = 'x' as loose, a collate ci = 'x' as strict, a || '' as c from b57c.t;
create materialized view b57c.mv as select a, b collate a57c.ci as b from b57c.t;
insert into b57c.t values (1, 'x', 'x', 'q', 'q'), (2, 'X', 'X', 'Q', 'Q');
insert into b57c.t values (1, 'X', 'y', 'q', 'q');
insert into b57c.t values (3, 'bad', 'bad', 'q', 'q');
insert into b57c.t values (3, 'good', 'bad', 'q', 'q');
create view public.shown57c as
  select 'col ' || attrelid::regclass || '.' || attname as what, collnamespace::regnamespace || '.' || collname as coll from pg_attribute join pg_collation c on c.oid = attcollation
    where attrelid in (select oid from pg_class where relnamespace in ('a57c'::regnamespace, 'b57c'::regnamespace)) and attnum > 0
  union all select 'type ' || t.oid::regtype, collnamespace::regnamespace || '.' || collname from pg_type t join pg_collation c on c.oid = typcollation where typnamespace in ('a57c'::regnamespace, 'b57c'::regnamespace)
  union all select 'range', collnamespace::regnamespace || '.' || collname from pg_range join pg_collation c on c.oid = rngcollation where rngtypid = 'a57c.ra'::regtype
  union all select 'key', collnamespace::regnamespace || '.' || collname from pg_partitioned_table, unnest(partcollation) k join pg_collation c on c.oid = k where partrelid = 'b57c.p2'::regclass;
select * from public.shown57c order by 1 collate "C", 2 collate "C";
select id, a = 'X' as a, b = 'X' as b, da = 'Q' as da, db = 'Q' as db from b57c.t order by id;
select id, loose, strict from b57c.v order by id;
select 'M'::a57c.ra is null;
select a57c.ra('a', 'c') @> 'B';
select ('x', 'X')::a57c.co = ('X', 'X')::a57c.co;
-- Printed for a path that finds the one, the other, or none.
select pg_get_indexdef('b57c.t_ab'::regclass);
select pg_get_viewdef('b57c.v'::regclass);
select pg_get_partkeydef('b57c.p2'::regclass);
set search_path = a57c, public;
select pg_get_indexdef('b57c.t_ab'::regclass);
select pg_get_viewdef('b57c.v'::regclass);
set search_path = public;
select pg_get_viewdef('b57c.mv'::regclass);
select pg_get_partkeydef('b57c.p2'::regclass);
explain (costs off) select a from b57c.t order by a, b collate a57c.ci;
select a = b from b57c.t;
select a collate a57c.ci = b collate b57c.ci from b57c.t;
create table b57c.i1(a text collate a57c.ci); create table b57c.i2(a text collate b57c.ci);
create table b57c.i3() inherits (b57c.i1, b57c.i2);
create or replace view b57c.mvv as select a from b57c.t; create or replace view b57c.mvv as select b as a from b57c.t;
create table b57c.fk(a text collate b57c.ci, id int, foreign key (id, a) references b57c.t (id, a));
alter table b57c.t add unique (id, a);
create table b57c.fk(a text collate b57c.ci, id int, foreign key (id, a) references b57c.t (id, a));
-- Renamed, moved: the same collation.
alter collation a57c.ci rename to loose;
alter collation a57c.loose set schema public;
select * from public.shown57c order by 1 collate "C", 2 collate "C";
select id, a = 'X' as a, b = 'X' as b, da = 'Q' as da, db = 'Q' as db from b57c.t order by id;
select pg_get_viewdef('b57c.v'::regclass);
insert into b57c.t values (1, 'X', 'y', 'q', 'q');
-- What a DROP takes: what uses that one, nothing of its namesake.
create collation a57c.ci from b57c.ci;
drop collation a57c.ci;
drop collation b57c.ci;
drop collation b57c.ci cascade;
select attname from pg_attribute where attrelid = 'b57c.t'::regclass and attnum > 0 and not attisdropped order by attnum;
select * from public.shown57c order by 1 collate "C", 2 collate "C";
drop schema b57c cascade;
drop schema a57c cascade;
drop collation public.loose cascade;
drop view public.shown57c;
-- the order of a type that is the same bytes as text (a cast WITHOUT FUNCTION), under a collation that isn't the bytes'
create collation a367_ci (provider = icu, locale = 'en-US'); create extension if not exists citext with schema public;
create table a367_cc (s citext collate a367_ci); insert into a367_cc values ('b'), ('A'), ('_x'), ('E'), ('Z'), ('a');
select string_agg(s::text, ' ' order by s) from a367_cc; select s::text, rank() over (order by s) from a367_cc order by s; create view a367_cv as select s::text as s from a367_cc order by a367_cc.s limit 3; select * from a367_cv;
set search_path = pg_catalog; select * from public.a367_cv; select s::text from public.a367_cc order by s desc limit 2; reset search_path;
drop view a367_cv; drop table a367_cc; drop collation a367_ci;
-- (what orders such a type isn't what makes two of its values equal, nor what a range over it holds)
create type a367_cr as range (subtype = citext);
select a367_cr('a', 'B') @> 'A'::citext, a367_cr('a', 'C') @> 'b'::citext, 'B'::citext <@ a367_cr('a', 'C'), a367_cr('b', 'C') @> 'a'::citext, a367_cr('a','B') = a367_cr('A','b');
create table a367_cq (id int, s citext, primary key (s)); insert into a367_cq values (1, 'x'), (2, 'Y'); insert into a367_cq values (3, 'X'); select q.id, p.id from a367_cq q join a367_cq p on q.s = p.s order by 1; select count(*) from (select s from a367_cq union select 'y'::citext) u; select s, count(*) from (select s from a367_cq union all select 'y') u group by s order by s;
select least('B'::citext, 'a'), greatest('B'::citext, 'a'), nullif('A'::citext, 'a'), 'A'::citext in ('b', 'a'), case 'A'::citext when 'a' then 1 end;
drop table a367_cq; drop type a367_cr;
