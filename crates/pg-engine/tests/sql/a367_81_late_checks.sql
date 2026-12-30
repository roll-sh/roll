-- A CHECK, a column's or a domain's, is prepared when the first row is checked: what its function's body names may be missing
-- as long as there is none, as in the restore of an empty table.
set check_function_bodies = off;
create schema app;
create table app.m(x int, y text);
insert into app.m values (7, 'm');
create function app.f1(int) returns int language sql stable as 'select max(x) + $1 from m';
create function app.f3(out p int, out q text) language sql stable as 'select x, y from m';
set search_path = '';
create table app.d(c int not null, constraint k check (app.f1(c) > 0), constraint a check (c < 100));
create table app.r(c int, check ((app.f3()).p > c));
create table app.z(c int, check (c > 1 / 0));
create domain app.dn as int check (app.f1(value) > 0);
create table app.n(c app.dn, e int);
create table app.p(c int, e int, check (app.f1(e) > 0)) partition by range (c);
create table app.p1 partition of app.p for values from (0) to (10);
-- No row, no error.
copy app.d (c) from stdin;
\.
copy app.r (c) from stdin;
\.
copy app.z (c) from stdin;
\.
copy app.n (c, e) from stdin;
\.
copy app.p (c, e) from stdin;
\.
insert into app.d(c) select 1 where false;
insert into app.r(c) select x from generate_series(1, 0) x;
insert into app.z(c) select 1 where false;
insert into app.p select 1, 1 where false;
update app.d set c = 1;
update app.r set c = 1;
update app.n set e = 1;
merge into app.d using (select 1 where false) s(x) on c = x when not matched then insert (c) values (x);
explain (costs off) insert into app.d(c) values (1);
prepare q as insert into app.d(c) values ($1);
alter table app.d add column e int;
-- The first row's: after its NOT NULLs, before any other CHECK is looked at.
insert into app.d(c) values (null);
insert into app.d(c) values (1);
insert into app.d(c) values (1000);
execute q(1);
insert into app.r(c) values (1);
insert into app.z(c) values (1);
insert into app.p values (1, 1);
insert into app.p1 values (1, 1);
copy app.d (c) from stdin;
1
\.
copy app.r (c) from stdin;
1
\.
copy app.z (c) from stdin;
1
\.
copy app.p (c, e) from stdin;
1	1
\.
copy app.n (c, e) from stdin;
1	1
\.
-- ON_ERROR ignore skips what a domain refuses, not what its CHECK raises: no row is left out unseen.
create function app.inv(int) returns int language sql stable as 'select 10 / $1';
create domain app.di as int check (app.inv(value) > 1);
create table app.i(c app.di);
copy app.n (c, e) from stdin with (on_error ignore);
1	1
\.
copy app.i from stdin with (on_error ignore);
2
0
\.
copy app.i from stdin with (on_error ignore);
2
10
x
\.
select * from app.i;
do 'begin insert into app.d(c) values (1); end';
-- An INSERT's plan coerces to the domain, rows or none.
insert into app.n(c) select 1 where false;
insert into app.n(c) values (1);
insert into app.n(e) values (1);
update app.n set c = 1;
-- Nor does a constant that fails in the body of a function it calls, or of one that calls.
create table app.o(i int);
insert into app.o values (1), (2);
create function app.fails(p int) returns table (a int) language sql as 'select 1 / 0 + i from app.o where i <= p';
create function app.most(p int) returns int language sql as 'select max(a) from app.fails(p)';
create function app.inl(p int) returns int language sql immutable as 'select 1 / 0 + p';
create function app.inl2(p int) returns int language sql immutable as 'select app.inl(p)';
create domain app.d1 as int check (app.most(value) > 0);
create domain app.d2 as int check (app.inl2(value) > 0);
create table app.c1(k int check (app.most(k) > 0), l int default app.most(1));
create table app.c2(k int check (app.inl2(k) > 0));
create table app.c3(k app.d1, l app.d2);
alter table app.o add constraint late check (app.most(i) > 0) not valid;
copy app.c1 (k) from stdin;
\.
copy app.c1 (k, l) from stdin;
\.
copy app.c2 from stdin;
\.
copy app.c3 from stdin;
\.
insert into app.c1 values (1, 1);
insert into app.c2 values (1);
select 1::app.d1;
-- What a row never comes to doesn't fail it, where the function isn't inlined.
create function app.st(p int) returns int language sql stable strict as 'select 1 / 0 + p from app.o limit 1';
create table app.a1(k int check (k > 0 or app.most(k) > 0));
create table app.a2(k int check (k > 0 or app.inl(k) > 0));
create table app.a3(k int check (case when k > 0 then true else app.st(k) > 0 end), l int default app.st(1));
create table app.a4(k int check (coalesce(k, app.most(k)) > 0));
create domain app.d3 as int check (value > 0 or app.most(value) > 0);
create table app.a5(k app.d3);
create function app.im(p int) returns int language sql immutable as 'select 1 / 0 + p from app.o limit 1';
create table app.a6(k int, g int generated always as (case when k > 0 then k else app.im(k) end) stored);
create index on app.a6 ((case when k > 0 then k else app.im(k) end));
insert into app.a1 values (1);
insert into app.a2 values (1);
insert into app.a3 values (1, 1);
insert into app.a4 values (1);
insert into app.a5 values (1);
insert into app.a6 values (1);
copy app.a1 from stdin;
2
\.
copy app.a2 from stdin;
2
\.
copy app.a3 (k, l) from stdin;
2	2
\.
copy app.a3 (k) from stdin;
\.
copy app.a4 from stdin;
2
\.
copy app.a5 from stdin;
2
\.
copy app.a6 (k) from stdin;
2
\.
update app.a1 set k = k + 1;
insert into app.a1 values (-1);
copy app.a5 from stdin;
-1
\.
insert into app.a6 values (-1);
select (select count(*) from app.a1), (select count(*) from app.a2), (select count(*) from app.a3), (select count(*) from app.a4), (select count(*) from app.a5), (select sum(g) from app.a6);
-- Found again, they check.
set search_path = app;
insert into app.d(c) values (1), (2);
insert into app.d(c) values (-10);
insert into app.r values (6), (7);
insert into app.n values (1, 1);
insert into app.n values (-8, 1);
select c from app.d order by c;
set search_path = '';
update app.d set c = 3 where c = 5;
update app.d set c = 3 where c = 1;
update app.n set e = 2;
select c from app.d order by c;
drop schema app cascade;
-- The CONTEXT of a domain's CHECK that fails before it sees a value.
reset search_path;
create function ctx_fails(int) returns int language plpgsql immutable as 'begin raise ''ctx fails''; end';
create domain ctx_d as int check (value > ctx_fails(0));
create table ctx_t(k ctx_d);
create function ctx_ins() returns void language plpgsql as 'begin insert into ctx_t values (1); end';
insert into ctx_t values (1);
select ctx_ins();
do 'begin execute ''insert into ctx_t values (1)''; end';
