-- As a view's (a367_76_unread_bodies), a SQL function's body isn't read when a CHECK, a default, a trigger's WHEN or
-- statistics over it are made: a dump's restore has an empty search_path, and a CHECK stands in its CREATE TABLE.
set check_function_bodies = off;
create schema app;
create table app.m(x int, y text);
insert into app.m values (7, 'm');
create table app.t(a int, b int);
insert into app.t values (1, 2);
create view app.v as select a, b from app.t;
create function app.tf() returns trigger language plpgsql as 'begin new.b := 0; return new; end';
create function app.f1(int) returns int language sql stable as 'select max(x) + $1 from m';
create function app.i1(int) returns int language sql immutable as 'select max(x) + $1 from m';
create function app.f3(out p int, out q text) language sql stable as 'select x, y from m';
set search_path = '';
create table app.c1(c int check (app.f1(c) > 0));
create table app.lk(like app.c1 including all);
create table app.ch(d int) inherits (app.c1);
alter table app.t add constraint k check (app.f1(a) > 0) not valid;
create domain app.d1 as int check (app.f1(value) > 0);
create table app.td(x app.d1);
alter domain app.d1 add constraint z check (app.f1(value) > 1) not valid;
create function app.g(a int default app.f1(1)) returns int language sql as 'select a';
alter view app.v alter column b set default app.f1(1);
create statistics app.s on (app.i1(a)), b from app.t;
create trigger tr before insert on app.t for each row when (app.f1(new.a) > 0) execute function app.tf();
create view app.v3 as select (app.f3()).q as q;
create view app.v4 as select (app.f3()).*;
-- What looks at rows does read it.
alter table app.t add constraint k2 check (app.f1(a) > 0);
alter table app.t validate constraint k;
insert into app.c1 values (1);
insert into app.t values (1, 1);
select 1::app.d1;
select app.g();
select * from app.v3;
create index on app.t ((app.i1(a)));
-- What is its own is still asked for.
create table app.c2(c int check (app.nope(c) > 0));
create table app.c3(c int check (app.f1(c)));
create table app.c4(c int check (d > 0));
-- With the path it was meant for it works.
set search_path = app;
insert into c1 values (1), (-1) returning *;
insert into c1 values (-9);
insert into lk values (-9);
insert into ch values (-9, 1);
alter table t validate constraint k;
insert into t values (1, 1) returning *;
insert into t values (-20, 1) returning *;
insert into v(a) values (-3) returning *;
select 1::d1;
select (-9)::d1;
select g();
select * from v3;
select * from v4;
select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where connamespace = 'app'::regnamespace and contype = 'c' order by 1, 2;
