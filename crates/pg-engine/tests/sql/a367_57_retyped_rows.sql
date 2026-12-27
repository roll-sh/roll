-- A stored definition that builds a value of a composite type, or of a table's row type, whose attribute gets another type after.
create schema a57y; set search_path = a57y, public;
create type ct as (x int, y text); create table rt(x int, y text);
create function wn() returns trigger language plpgsql as 'begin raise notice ''fired''; return new; end';
create domain dx as int check ((row(value, 'a')::ct).x < 100); create domain dr as int check ((row(value, 'a')::rt).x < 100);
create table c(id int, d dx, e dr, g int generated always as ((row(id, 'a')::ct).x) stored, h int generated always as ((row(id, 'a')::rt).x) stored, check ((row(id, 'b')::ct).x < 100), constraint cr check ((row(id, 'b')::rt).x < 100), constraint cw check (row(id, 'b')::ct = row(id, 'b')::ct), constraint cn check (row(id, 'b')::ct is not null));
create index c_i on c (((row(id, 'i')::ct).x + 1)); create index c_p on c (id) where (row(id, 'p')::ct).x > 0; create index c_r on c (((row(id, 'i')::rt).x + 1)); create statistics c_s on ((row(id, 's')::ct).x), id from c;
create trigger tg before insert on c for each row when ((row(new.id, 'w')::ct).x > 0) execute function wn();
create view v as select id, (row(id, 'v')::ct).x as vx, (row(id, 'v')::rt).x as vr from c; create function f(i int) returns int begin atomic select (row(i, 'f')::ct).x + (row(i, 'f')::rt).x; end;
create table lg(m int); create rule r as on delete to c where (row(old.id, 'r')::ct).x > 0 do also insert into lg values ((row(old.id, 'r')::ct).x);
insert into c(id, d, e) values (1, 1, 1); create table k(id int, k int default (row(7, 'a')::ct).x); insert into k(id) values (1);
-- The other attribute: what reads x goes on, a whole row is an error when it is computed.
alter type ct alter attribute y type varchar; alter table rt alter y type varchar;
insert into c(id, d, e) values (2, 2, 2);
alter table c drop constraint cw;
insert into c(id, d, e) values (2, 2, 2);
insert into c(id, d, e) values (200, 2, 2);
insert into c(id, d, e) values (3, 200, 2);
insert into c(id, d, e) values (3, 2, 200);
insert into k(id) values (2);
select * from k; drop table k;
select * from c order by id; select * from v order by id; select f(id) from c order by 1; analyze c;
delete from c where id = 1; select * from lg;
set enable_seqscan = off; select id from c where (row(id, 'i')::ct).x + 1 = 3; select id from c where (row(id, 'i')::rt).x + 1 = 3; reset enable_seqscan;
select conname, pg_get_constraintdef(oid) from pg_constraint where connamespace = 'a57y'::regnamespace and contype = 'c' order by 1;
select pg_get_viewdef('v'::regclass), pg_get_indexdef('c_i'::regclass), pg_get_indexdef('c_p'::regclass), pg_get_functiondef('f'::regproc);
select pg_get_expr(adbin, adrelid) from pg_attrdef where adrelid = 'c'::regclass order by adnum;
-- The one that is read: refused where it can't follow.
alter type ct alter attribute x type bigint;
alter table rt alter x type bigint;
drop view v;
alter type ct alter attribute x type bigint;
drop trigger tg on c;
alter type ct alter attribute x type bigint;
drop function f(int);
alter type ct alter attribute x type bigint;
drop rule r on c;
alter type ct alter attribute x type bigint;
alter table rt alter x type bigint;
alter table c drop g, drop h;
create policy p on c using ((row(id, 'p')::ct).x > 0);
alter type ct alter attribute x type bigint;
drop policy p on c;
-- Constraints, indexes and statistics are made anew.
alter table c alter d type int, alter e type int; drop domain dx, dr;
alter type ct alter attribute x type bigint; alter table rt alter x type bigint;
select conname, pg_get_constraintdef(oid) from pg_constraint where connamespace = 'a57y'::regnamespace and contype = 'c' order by 1;
select pg_get_indexdef('c_i'::regclass), pg_get_indexdef('c_p'::regclass), pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxname = 'c_s';
select a.attrelid::regclass, format_type(atttypid, atttypmod) from pg_attribute a where attrelid in ('c_i'::regclass, 'c_r'::regclass) order by 1::text;
insert into c(id) values (5); insert into c(id) values (500); analyze c;
set enable_seqscan = off; select id from c where (row(id, 'i')::ct).x + 1 = 3; select id from c where (row(id, 'i')::ct).x + 1 = 6; select id from c where (row(id, 'i')::rt).x + 1 = 6; drop index c_r; explain (costs off) select id from c where (row(id, 'i')::ct).x + 1 = 6; reset enable_seqscan;
-- A materialized view's index, and two attributes at once.
create type c2 as (a int, b int, c text);

create materialized view mv as select 3 as id; create index mv_i on mv (((row(id, id, 'z')::c2).a + 1));
create table t2(id int, check ((row(id, id, 'z')::c2).a + (row(id, id, 'z')::c2).b < 50)); insert into t2 values (1);
alter type c2 alter attribute a type bigint, alter attribute b type numeric;
insert into t2 values (2); insert into t2 values (30);
set enable_seqscan = off; select * from mv where (row(id, id, 'z')::c2).a + 1 = 4; reset enable_seqscan;
select pg_get_constraintdef(oid) from pg_constraint where conrelid = 't2'::regclass; select format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'mv_i'::regclass;
-- Added, dropped, renamed.
alter type c2 add attribute d date; alter type c2 rename attribute a to aa; insert into t2 values (3); alter type c2 drop attribute c; insert into t2 values (4); select * from t2 order by 1;
-- A partition key that reads it.
create type c3 as (a int, b text); create table h(id int) partition by hash (((row(id, 'z')::c3).a)); create table h0 partition of h for values with (modulus 1, remainder 0); insert into h values (5);
alter type c3 alter attribute b type varchar; insert into h values (6); select * from h order by 1;
alter type c3 alter attribute a type bigint;
insert into h values (7); select * from h where (row(id, 'z')::c3).a = 5;
drop schema a57y cascade;
