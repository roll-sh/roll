-- A literal of a composite type is checked where it is written against a field's domain that is over a composite type of its own.
create type inn as (a int, b text);
create domain di as inn check ((value).a > 0);
create type outr as (f di, g text);
create table t(id int);
create table c1(id int, check ('("(-1,x)",y)'::outr is not null));
create table c2(id int, check (id > 0 or '("(-1,x)",y)'::outr is null));
create table c3(id int, check ('("(1,x)",y)'::outr is not null));
insert into c3 values (1);
create view v1 as select '("(-1,x)",y)'::outr as r;
create view v2 as select '("(1,x)",y)'::outr as r;
create table d1(id int, r outr default '("(-1,x)",y)');
create policy p1 on t using ('("(-1,x)",y)'::outr is not null);
create table d2(id int, r outr default '("(1,x)",y)');
insert into d2(id) values (1) returning r;
select '("(-1,x)",y)'::outr;
-- One composite type in another, and a table's row type.
create type deep as (i inn, c int);
create domain dd as deep check (((value).i).a > 0);
create type outd as (f dd);
create table c4(id int, check ('("(""(-1,x)"",1)")'::outd is not null));
create table c5(id int, check ('("(""(1,x)"",1)")'::outd is not null));
create table src(a int, b text);
create domain dr as src check ((value).a > 0);
create type outt as (f dr);
create table c6(id int, check ('("(-1,x)")'::outt is not null));
create table c7(id int, check ('("(1,x)")'::outt is not null));
