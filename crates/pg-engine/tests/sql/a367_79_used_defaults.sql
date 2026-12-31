-- A default is looked at by the statement that uses it, no other: a dump's restore, with an empty search_path, gives every
-- column, and the function a default calls may name a table without its schema.
set check_function_bodies = off;
create schema app;
create table app.m(x int);
insert into app.m values (7);
create function app.f1(int) returns int language sql as 'select max(x) + $1 from m';
create function app.s1() returns setof int language sql as 'select x from m';
create domain app.dd as int default app.f1(2);
set search_path = '';
create table app.d(c int default app.f1(1), e int);
create table app.dom(c app.dd, e int);
create table app.p(c int default app.f1(1), e int) partition by range (e);
create table app.p1 partition of app.p for values from (0) to (10);
create view app.v as select c, e from app.d;
insert into app.d(c, e) values (1, 2);
insert into app.d select 3, 4;
insert into app.d(e, c) values (5, 6), (7, 8) returning *;
insert into app.dom values (1, 2);
insert into app.p values (1, 2);
insert into app.v values (9, 10);
update app.d set e = 0 where c = 1;
update app.d set c = 2 where c = 1;
delete from app.d where c = 9;
merge into app.d using (values (1), (50)) s(k) on d.c = s.k when not matched then insert (c, e) values (k, k);
copy app.d (c, e) from stdin;
10	11
\.
copy app.p (c, e) from stdin;
10	3
\.
select * from app.d order by 1;
select * from app.p order by 1;
-- Used, it fails, whichever way.
insert into app.d(e) values (1);
insert into app.d values (default, 1);
insert into app.d(e) select 1 where false;
insert into app.d default values;
insert into app.dom(e) values (1);
insert into app.p(e) values (1);
insert into app.v(e) values (1);
update app.d set c = default;
copy app.d (e) from stdin;
\.
merge into app.d using (values (60)) s(k) on d.c = s.k when not matched then insert (e) values (k);
alter table app.d add column z int default app.f1(3);
prepare ins as insert into app.d(e) values (1);
create function app.w() returns void language sql begin atomic insert into app.d(e) values (77); end;
create rule r as on delete to app.dom do also insert into app.d(e) values (78);
-- And with the path it was meant for it works.
set search_path = app;
insert into d(e) values (20) returning *;
insert into dom(e) values (20) returning *;
insert into p(e) values (5) returning *;
update d set c = default where e = 11 returning *;
copy d (e) from stdin;
30
\.
select w();
delete from dom;
select * from d where e >= 20 order by 2;
