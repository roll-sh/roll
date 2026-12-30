-- A CHECK is prepared by each execution, when it checks its first row: what a function gives that planning runs, or raises, is that
-- execution's alone, whoever keeps the plan.
create table cfg(x int);
create function lim() returns int language plpgsql immutable as 'declare v int; begin select x into v from cfg; raise notice ''lim %'', v; if v is null then raise ''no config''; end if; return v; end';
create function over_lim(int) returns boolean language sql immutable as 'select $1 > lim()';
create table t(k int, check (k > lim()));
create table s(k int, check (over_lim(k)));
create function ins(int) returns void language plpgsql as 'begin insert into t(k) values ($1); end';
prepare q(int) as insert into t(k) values ($1);
prepare qs(int) as insert into s(k) values ($1);
prepare u(int) as update t set k = k + $1;
execute q(1);
execute u(1);
select ins(1);
select ins(1);
insert into cfg values (0);
execute q(1);
execute q(2);
set client_min_messages = warning;
execute qs(1);
reset client_min_messages;
execute u(1);
select ins(3);
insert into t select g from generate_series(5, 7) g;
update cfg set x = 50;
execute q(9);
set client_min_messages = warning;
execute qs(9);
reset client_min_messages;
execute u(0);
select ins(9);
truncate t;
execute u(1);
update cfg set x = 0;
execute u(1);
execute q(1);
select k from t order by k;
-- In a partition too.
create table p(k int, check (k > lim())) partition by range (k);
create table p1 partition of p for values from (0) to (100);
prepare qp(int) as insert into p values ($1);
truncate cfg;
execute qp(1);
insert into cfg values (0);
execute qp(1);
-- A stored generated column that is computed again is checked again, though it has the value it had.
create domain d as int;
create table g(a int, o int, g d generated always as (a - 5) stored);
insert into g values (1, 1);
alter domain d add check (value > 0) not valid;
update g set o = 2;
update g set a = 1 where a = 1;
update g set a = 9;
-- A strict function with a NULL: its other arguments are simplified first.
create function st(int, int) returns int language sql immutable strict as 'select $1';
create function sp(int, int) returns int language plpgsql immutable strict as 'begin return $1; end';
create table n1(k int, check (st(1 / 0, null) > 0 or k > 0));
create table n2(k int, check (sp(1 / 0, null) > 0 or k > 0));
insert into n1 values (1);
insert into n2 values (1);
copy n1 from stdin;
1
\.
copy n2 from stdin;
1
\.
-- A domain over a composite type owes the domains of its fields.
create domain e as int check (value < 4);
create type c as (a e, b int);
create domain dc as c check ((value).b > 0);
create table w(k dc);
create table wa(k dc[]);
copy w from stdin;
(9,1)
\.
copy wa from stdin;
{"(9,1)"}
\.
copy w from stdin with (on_error ignore);
(9,1)
(1,0)
(1,1)
\.
select * from w;
-- ON_ERROR ignore: a CHECK that casts to another domain raises, it doesn't refuse.
create domain other as int check (value > 10);
create domain casts as int check (value::other > 0);
create table oc(k casts);
copy oc from stdin with (on_error ignore);
1
\.
select count(*) from oc;
