-- A definition means what its author's search path made of it when it was written, in every kind of definition, also
-- when a statement prints it to make it anew.
create schema own56;
create schema oth56;
create function own56.lower(varchar) returns text language sql immutable as $$ select 'own:' || pg_catalog.lower($1) $$;
create function own56.lower(text) returns text language sql immutable as $$ select 'ownt:' || pg_catalog.lower($1) $$;
create function own56.abs(int) returns int language sql immutable as $$ select 1000 + $1 $$;
create function oth56.abs(int) returns int language sql immutable as $$ select 9000 + $1 $$;
create function own56.eqq(int, int) returns bool language sql immutable as $$ select $1 % 10 operator(pg_catalog.=) $2 % 10 $$;
create operator own56.= (function = own56.eqq, leftarg = int, rightarg = int);
create type own56.mood as enum ('sad', 'ok');
set search_path = own56, pg_catalog;
create table t(a int default abs(1), b varchar(20) default lower('B'::varchar), g int generated always as (abs(a)) stored,
  m mood default 'ok', constraint c1 check (abs(a) > 500), constraint c2 check (a = 1 or lower(b) <> 'own:bad'), k int constraint c3 check (k = 11));
create sequence sq;
alter table t add column s int default nextval('sq'), add column h int default abs(2) + 1, add constraint c4 check (lower(b) like 'own:%');
alter table t alter column k set default abs(5);
create table ser(id serial, "Od d" bigserial);
create index ix1 on t (lower(b), abs(a)) where abs(a) > 0;
create statistics st on (abs(a)), (lower(b)) from t;
create policy po on t using (abs(a) > 1000 and a = 1);
create function trg() returns trigger language plpgsql as $$ begin raise notice 'fired %', new.a; return new; end $$;
create trigger tr before insert on t for each row when (abs(new.a) = 1001) execute function trg();
create domain d as int default abs(3) check (abs(value) > 1000);
alter domain d add constraint d2 check (value = 13 or abs(value) = 1004);
alter domain d set default abs(4);
create table pt(a int) partition by range (abs(a));
create table p1 partition of pt for values from (1000) to (2000);
create function fd(x int default abs(7), y mood default 'sad') returns int language sql begin atomic select abs(x) + abs(1); end;
create function fr(x int) returns bool language sql return abs(x) = 1 or x = 11;
create function f2(x int) returns int language sql begin atomic select abs(1); select abs(x); end;
create view v as select abs(a) x, lower(b) y, a = 11 z, 'ok'::mood m from t where a = 1;
alter view v alter column x set default abs(8);
create materialized view mv as select abs(a) x, lower(b) y from t;
create table l(like t including all);
create table ch() inherits (t);
create table ch2(a int default abs(6), constraint c1 check (abs(a) > 500)) inherits (t);
create view w as select 1 as n;
create rule "_RETURN" as on select to w do instead select abs(9) as n;
create table ex(a int, exclude using btree (abs(a) with operator(pg_catalog.=)) where (abs(a) > 1000));
create table log(n int);
create rule r as on insert to log where abs(new.n) = 1 do also notify x;
create rule ru as on delete to log where old.n = 11 do instead insert into log values (abs(old.n));
insert into t(k) values (1);
insert into log values (1);
delete from log;
create view shown as select 'c ' || conname || ' ' || pg_get_constraintdef(oid) as def from pg_constraint
    where contype = 'c' and connamespace = 'own56'::regnamespace
  union all select 'd ' || adrelid::regclass || '.' || adnum || ' ' || pg_get_expr(adbin, adrelid) from pg_attrdef
  union all select 'i ' || indexrelid::regclass || ' ' || pg_get_indexdef(indexrelid) from pg_index where indrelid in ('t'::regclass, 'l'::regclass, 'ex'::regclass)
  union all select 'p ' || pg_get_expr(polqual, polrelid) from pg_policy
  union all select 's ' || pg_get_statisticsobjdef(oid) from pg_statistic_ext
  union all select 't ' || pg_get_triggerdef(oid) from pg_trigger where not tgisinternal
  union all select 'v ' || ev_class::regclass || ' ' || pg_get_ruledef(oid) from pg_rewrite where ev_class::regclass::text in ('v', 'mv', 'w', 'log', 'own56.v', 'own56.mv', 'own56.w', 'own56.log')
  union all select 'k ' || pg_get_partkeydef('own56.pt'::regclass)
  union all select 'f ' || proname || coalesce(pg_get_function_sqlbody(oid), '-') || pg_get_function_arguments(oid) from pg_proc where proname in ('fd', 'fr', 'f2');
select def from shown order by def collate "C";
-- Seen, and used, by someone with another path.
set search_path = oth56, public;
select def from own56.shown order by def collate "C";
insert into own56.t(k) values (1);
insert into own56.t(a) values (1), (11);
insert into own56.t(k) values (2);
insert into own56.t(a, b) values (2, 'bad');
insert into own56.l(k) values (1);
insert into own56.ch2 default values;
insert into own56.ser default values;
insert into own56.pt values (1), (999), (1000);
insert into own56.log values (11);
delete from own56.log;
table own56.log;
insert into own56.ex values (1), (-1), (-1), (2);
insert into own56.ex values (2);
select own56.fd(), own56.fr(1), own56.fr(21), own56.f2(1), 4::own56.d, 13::own56.d;
select 5::own56.d;
select * from own56.v order by 1, 2;
select * from own56.w;
refresh materialized view own56.mv;
select * from own56.mv order by 1, 2;
select a, b, g, k, s, h from own56.t order by s;
-- Printed to be made anew: ALTER COLUMN TYPE, one column and two at once, under the author's path and under another.
set search_path = own56, pg_catalog;
create table alt(a int, b int, c varchar(10) default lower('X'::varchar), constraint a1 check (abs(a) > 1000 and a = b), constraint a2 check (lower(c) <> 'zz'));
create index alt_ix on alt (abs(a), lower(c)) where lower(c) <> 'q';
insert into alt values (1, 11, 'C');
alter table alt alter c type varchar(12);
alter table alt alter c type text;
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'alt'::regclass order by 1;
select pg_get_indexdef('alt_ix'::regclass), pg_get_expr(adbin, adrelid) from pg_attrdef where adrelid = 'alt'::regclass;
set search_path = oth56, public;
alter table own56.alt alter c type varchar(14);
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'own56.alt'::regclass order by 1;
create table two(x int, y int, check (x = y), check (abs(x) > 9000 or x < y), check (x < y));
create index two_ix on two ((x < y)) where x < y;
alter table two alter x type bigint, alter y type bigint;
alter table two alter x type text, alter y type text;
create table two2(x int, y int, check (x < y), check (x + y > 0), check (pg_catalog.lower(x::text) <> 'q'));
create index two2_ix on two2 ((x < y)) where x < y;
insert into two2 values (1, 2);
alter table two2 alter x type text, alter y type text;
alter table two2 drop constraint two2_check1;
alter table two2 alter x type text, alter y type text;
alter table two2 alter x type text;
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid in ('two'::regclass, 'two2'::regclass) order by 1;
select pg_get_indexdef('two_ix'::regclass), pg_get_indexdef('two2_ix'::regclass);
-- What doesn't bind is an error of the statement, and stores nothing.
alter table two add constraint bad check (nosuch(x) = 1);
alter table two add constraint bad check (own56.lower(x) = 1);
alter table two add column z int default nosuch(1);
create table bad(a int, b int generated always as (nosuch(a)) stored);
create table bad(a int, check (nosuch(a) > 1));
create index bad on two (nosuch(x));
create policy bad on two using (nosuch(x));
create domain bad as int check (nosuch(value));
create function bad(int) returns int language sql return nosuch($1);
create function bad(int default nosuch(1)) returns int language sql return 1;
create rule bad as on insert to two where nosuch(new.x) do nothing;
create view bad as select nosuch(x) from two;
create materialized view bad as select nosuch(x) from two;
create statistics bad on (nosuch(x)), y from two;
-- A function that is a built-in one by another name shows its own.
create function oth56.my_eq(int, int) returns bool language internal strict immutable parallel safe as 'int4eq';
create function own56.my_eq2(int, int) returns bool language internal strict immutable parallel safe as 'int4eq';
explain (costs off) select * from own56.log where my_eq(n, 4) and own56.my_eq2(n, 4);
drop schema own56 cascade;
drop schema oth56 cascade;
