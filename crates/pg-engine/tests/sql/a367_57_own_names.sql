-- A table's columns written with its name in what is stored with the table, and what a renamed enum's functions are.
create table t(id int);
alter table t add constraint q1 check (t.id is distinct from 77);
alter table t add constraint q2 check (t.id <> 78);
alter table t add constraint q3 check (public.t.id <> 78);
create table u(id int, check (u.id <> 78), check (public.u.id <> 78));
create function f(int, int) returns bool language sql as $$ select true $$;
create type e as enum ('a');
create function f(e, e) returns bool language sql as $$ select true $$;
alter type e rename to e2;
create or replace function f(e2, e2) returns bool language sql as $$ select false $$; select f('a'::e2, 'a'::e2);
drop function f(e2, e2);
create table p(a int); create table c() inherits (p); alter table p add check (p.a > 0);
alter table p add check (a > 0); select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where contype = 'c' and conrelid <> 0 order by 1, 2;
insert into c values (1);
drop table p cascade; drop table t, u; drop function f(int, int); drop type e2;
create table t(id int, b int); create policy p on t using (public.t.id > 1 and exists (select from pg_class where t.id <> 0 and public.t.b > 0));
select qual from pg_policies where tablename = 't'; create index on t ((t.id + public.t.b)) where public.t.id > 0; select pg_get_indexdef('t_expr_idx'::regclass);
create table g(a int, b int generated always as (g.a + public.g.a) stored); insert into g values (2); table g; update public.g set a = 3 where public.g.a = 2; table g;
drop table t, g;
-- A ROW() in a view keeps the columns its type had.
create type rt as (a int, b text); create view rv as select (g, g::text)::rt as r from generate_series(1, 2) g; create table ck(x int, y text, check ((x, y)::rt <> (1, 'n')::rt or x > 5));
alter type rt alter attribute b type varchar(4) cascade; insert into ck values (9, 'a'); insert into ck values (1, 'a'); drop view rv;
alter type rt alter attribute b type text cascade; insert into ck values (9, 'a'); insert into ck values (1, 'n'); drop table ck; drop type rt;
create schema s; create schema t; create function s.f(int) returns int language sql immutable as 'select 1'; create function t.f(bigint) returns int language sql immutable as 'select 2'; create function s.g(int) returns int language sql immutable as 'select 1'; create function t.g(bigint) returns int language sql immutable as 'select 2';
create table a(i int, j int, check (s.f(i) < 5), check (s.g(j) < 5)); create index ai on a (s.f(i)); create statistics st on (s.f(i)) from a;
set search_path = t, s, public; alter table a alter column i type bigint; reset search_path; alter table a alter column j type bigint;
select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'a'::regclass and contype = 'c' order by conname; select pg_get_indexdef('ai'::regclass); select pg_get_statisticsobjdef(oid) from pg_statistic_ext;
set client_min_messages = warning; drop schema s, t cascade; drop table a;
