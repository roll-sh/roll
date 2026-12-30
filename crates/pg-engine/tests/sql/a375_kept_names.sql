-- A statement that is kept goes on to mean the types it was first analyzed with, when a table or a type takes the name in a schema that comes before.
create schema a375kn1; create schema a375kn2; create type a375kn2.st as enum ('open', 'done'); create table a375kn2.k (v text, t text);
set search_path = a375kn1, a375kn2;
prepare p1(st) as select $1; prepare p2 as select 'open'::st as x; prepare p3 as select 'done'::st > 'open'::st as x; prepare p4 as select '{open}'::_st as x, '{done}'::st[] as y;
prepare p5 as select 'st'::regtype::oid::regtype::text as x; prepare p7(text) as select $1::st as x, null::st is null as y;
create function f1(text) returns text language plpgsql as 'declare x st := $1::st; y _st; begin y := array[x]; return x::text || y::text; end';
create function f2(text) returns text language plpgsql as 'declare r text; begin insert into k values ($1::st::text); select pg_typeof(null::st)::oid::regtype::text into r; return r; end';
create function f3(text) returns text language plpgsql as 'declare r text; begin execute ''select pg_typeof(null::st)::oid::regtype::text'' into r; return r; end';
create function f5(text) returns text language sql volatile as 'insert into k values ($1::st::text); select ''done''::st::text';
create function f7(text) returns text language plpgsql as 'declare a text; b text; begin a := f3($1); b := f1($1); return a || b; end';
create function f8() returns trigger language plpgsql as 'declare x st := new.v::st; begin new.t := x::text || (null::st is null)::text; return new; end'; create trigger t before insert on k for each row when (new.t = 'trigger') execute function f8();
select f1('open'), f2('open'), f3('open'), f5('open'), f7('open'); execute p1('open'); execute p2; insert into k values ('done', 'trigger') returning *;
create table a375kn1.st (z int);
execute p1('done'); execute p2; execute p3; execute p4; execute p5; execute p7('open');
select f1('done'), f2('done'), f3('done'), f5('done'), f7('done'); insert into k values ('open', 'trigger') returning *;
select 'open'::st;
drop table a375kn1.st; create type a375kn1.st as enum ('done', 'open');
execute p1('done'); execute p2; execute p3; execute p4; execute p5; execute p7('open');
select f1('done'), f2('done'), f3('done'), f5('done'), f7('done');
select 'done'::st > 'open'::st, pg_typeof('open'::st)::oid::regtype::text;
-- another path, and back
set search_path = a375kn1; execute p3; set search_path = a375kn1, a375kn2;
-- a function that is made again is analyzed again
create or replace function f1(text) returns text language plpgsql as 'declare x st := $1::st; begin return x::text || (x > ''open''::st)::text; end'; select f1('done');
do $$ declare x st := 'done'; begin raise notice '% %', x, x > 'open'::st; end $$;
deallocate all; reset search_path; set client_min_messages = warning; drop schema a375kn1, a375kn2 cascade; reset client_min_messages;

-- With values in place of the parameters, too (a custom plan)
create schema a375kn1; create schema a375kn2; set search_path = a375kn1, a375kn2; create type a375kn2.st as enum ('open', 'done'); create table a375kn2.k (s a375kn2.st); insert into k values ('open'), ('done');
prepare c1(text) as select $1::st > 'done'::st as x; prepare c2(text) as select count(*) from k where s >= $1::st; prepare c3(text) as select $1::regtype::oid::regtype::text as x;
create function d1() returns text language plpgsql as 'declare a st := ''open''; begin return pg_typeof(a)::oid::regtype::text || (a > ''done''); end';
create function d2() returns text language plpgsql as 'declare a st := ''open''; begin return pg_typeof(a)::oid::regtype::text || '' '' || pg_typeof(''open''::st)::oid::regtype::text; end';
create function d3() returns text language plpgsql as 'declare a st := ''open''; begin return pg_typeof(a)::oid::regtype::text || '' '' || pg_typeof(''open''::st)::oid::regtype::text; end'; select d3();
create function d4(n int) returns text language plpgsql as 'begin if n = 1 then return (''open''::st > ''done''::st)::text; else return (''open''::st >= ''done''::st)::text; end if; end'; select d4(1);
create function d5(x anyelement) returns text language plpgsql as 'declare a st := ''open''; begin return pg_typeof(a)::oid::regtype::text; end'; select d5(1);
create function d6() returns trigger language plpgsql as 'declare a st := ''open''; begin new.v := pg_typeof(a)::oid::regtype::text; return new; end';
create table a375kn2.t1 (v text); create table a375kn2.t2 (v text); create trigger g before insert on t1 for each row execute function d6(); create trigger g before insert on t2 for each row execute function d6(); insert into t1 values (null) returning v;
create function d7(n int) returns text language sql volatile as 'select 1; select pg_typeof(''open''::st)::oid::regtype::text'; select d7(1);
create type a375kn1.st as enum ('done', 'open');
execute c1('open'); execute c1('open'); execute c1('open'); execute c1('open'); execute c1('open'); execute c1('open'); execute c1('open'); execute c2('done'); execute c3('st');
-- what a function declares is compiled with it, each statement is analyzed when it first runs; for each trigger and type of argument
select d1(), d2(), d3(), d4(1), d4(2), d5(1), d5('x'::text), d7(1); insert into t1 values (null) returning v; insert into t2 values (null) returning v;
-- a function that changes is compiled again; DISCARD PLANS is for the statements
discard plans; execute c1('open'); select d2(), d3(), d7(1);
alter function d3() cost 7; select d3(); create or replace function d7(n int) returns text language sql volatile as 'select 1; select pg_typeof(''open''::st)::oid::regtype::text'; select d7(1);
deallocate all; drop type a375kn1.st cascade;

-- A type is what is meant, not its name: one that is renamed stays, another of the name isn't it
prepare r1 as select pg_typeof('open'::st)::oid::regtype::text || ('open'::st > 'done'::st) as x; prepare r2 as select pg_typeof('open'::a375kn2.st)::oid::regtype::text as x; prepare r3(text) as select $1::st > 'done'::st as x; prepare r4 as select 'st'::regtype::text as x;
prepare r5(text) as select count(*) from k where s = $1::st; create domain a375kn2.dm as int check (value > 0); prepare r6(int) as select $1::dm::int as x;
create function e1() returns text language plpgsql as 'declare a st := ''open''; begin return pg_typeof(a)::oid::regtype::text || '' '' || pg_typeof(''open''::st)::oid::regtype::text; end'; select e1();
create function e2() returns text language sql volatile as 'select 1; select pg_typeof(''open''::st)::oid::regtype::text'; select e2();
create function e3() returns bigint language plpgsql as 'begin return (select count(*) from k where s = ''open''::st); end'; select e3();
create function e4() returns bigint language plpgsql as 'declare a st := ''open''; begin return (select count(*) from k where s = a); end'; select e4();
alter type st rename to st_old; alter domain dm rename to dm_old; execute r1; execute r2; execute r4; select e1(), e2(), e3();
create type a375kn2.st as enum ('done', 'open'); create domain a375kn2.dm as int; execute r1; execute r2; execute r3('open'); execute r4; execute r5('open'); execute r6(-1); select e1(), e2(), e3(), e4();
-- the column follows: what reads the table is analyzed again (not what a function declares)
alter table k alter s type st using s::text::st; execute r5('open'); select e3(); select e4(); execute r1; select e1();
create or replace function e4() returns bigint language plpgsql as 'declare a st := ''open''; begin return (select count(*) from k where s = a); end'; select e4();
deallocate all;

-- What else has a statement analyzed again: a relation it reads, a function it calls, any schema or operator
create table a375kn2.m (a int); create view a375kn2.w as select 1 a; create function a375kn2.fn() returns int language plpgsql as 'begin return 1; end';
prepare a1 as select pg_typeof('open'::st)::oid::regtype::text as x; prepare a2 as select pg_typeof('open'::st)::oid::regtype::text as x from (select 1) y left join m on true; prepare a3 as select pg_typeof('open'::st)::oid::regtype::text as x from w; prepare a4 as select pg_typeof('open'::st)::oid::regtype::text || fn() as x; prepare a5 as select pg_typeof('open'::st)::oid::regtype::text as x from (select 1) y left join m on true;
create type a375kn1.st as enum ('x', 'open'); execute a1; execute a2; execute a3; execute a4;
alter table m add b int; execute a1; execute a2; execute a3; execute a4; create or replace view w as select 2 a; execute a1; execute a3; execute a4; alter function fn() cost 5; execute a1; execute a4;
create schema a375kn3; execute a1; deallocate all; drop schema a375kn3; drop type a375kn1.st;
prepare a1 as select pg_typeof('open'::st)::oid::regtype::text as x; create type a375kn1.st as enum ('x', 'open'); execute a1; create operator a375kn2.=== (function = int4eq, leftarg = int, rightarg = int); execute a1; deallocate all; drop type a375kn1.st;
prepare a5 as select pg_typeof('open'::st)::oid::regtype::text as x from (select 1) y left join m on true; create type a375kn1.st as enum ('x', 'open'); execute a5; create index on m (a); execute a5;
deallocate all; reset search_path; set client_min_messages = warning; drop schema a375kn1, a375kn2 cascade;
