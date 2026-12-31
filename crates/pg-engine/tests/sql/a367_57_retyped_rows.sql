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
-- Through a function that returns the type, in another type, in an exclusion constraint, beside an attribute that is added.
create type c4 as (x int, y text); create type o4 as (o c4, n int); create function mk(int) returns c4 language sql immutable as 'select $1, $1::text'; create function mp(int) returns c4 language plpgsql immutable as 'declare r a57y.c4; begin r.x := $1; r.y := $1; return r; end';
create table m(id int, check ((mk(id)).y <> 'q'), check (((row(row(id, 'b')::c4, 1)::o4).o).y <> 'q'), check ((row(row(id, 'b')::c4, 1)::o4).n > 0)); create view mv4 as select (mk(id)).x is null as n from m; create index m_p on m (((mp(id)).x)); create table x4(id int, exclude using btree (((row(id, 'a' || id)::c4).x) with =)); create table a4(id int, check ((row(id, id::text)::c4).x > 0)); insert into m values (1); insert into x4 values (1); insert into a4 values (1); select mp(1);
alter type c4 alter attribute y type varchar; insert into m values (2); select * from m order by 1;
drop view mv4; insert into a4 values (-2);
alter type c4 alter attribute x type bigint, add attribute z date;
drop table a4; alter type c4 alter attribute x type bigint, add attribute z date; create or replace function mk(int) returns c4 language sql immutable as 'select $1, $1::text, null::date'; insert into m values (3); insert into x4 values (1);
insert into x4 values (2);
select pg_get_constraintdef(oid) from pg_constraint where conrelid in ('x4'::regclass, 'm'::regclass) order by 1; drop table m, x4;
-- Another collation alone; rows a CHECK made anew doesn't hold for.
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create type c5 as (x int, w text); create function nw(text) returns c5 language sql immutable as 'select 1, $1'; create table n(z text, check ((nw(z)).w <> 'bad')); insert into n values ('A');
alter type c5 alter attribute w type text collate ci; insert into n values ('BAD');
create function sg(int) returns int language sql immutable as 'select $1'; create function sg(bigint) returns int language sql immutable as 'select -1'; create table q5(id int, check (sg((row(id, 'a')::c5).x) > 0)); insert into q5 values (1);
alter type c5 alter attribute x type bigint;
insert into q5 values (2); select * from q5 order by 1;
create type c8 as (x int, y text); create table x8(id int, exclude using btree (((row(id, 'a')::c8).x) with =)); create table y8(id int, exclude using btree (((row(id, 'a' || id)::c8).y) with =)); insert into x8 values (1);
alter type c8 alter attribute x type bigint; alter type c8 alter attribute y type varchar; insert into y8 values (1);
insert into x8 values (1);
insert into y8 values (1);
-- An index is built again before a CHECK is looked at; an attribute dropped after another was retyped.
create type c6 as (x int, y text); create table u6(z int); create unique index u6_u on u6 (((row(1, z::text)::c6).y)); insert into u6 values (10), (11); create table k6(z text, check (length((row(1, z)::c6).y) > 1)); insert into k6 values ('abc');
alter type c6 alter attribute y type varchar(1);
delete from u6 where z = 11; alter type c6 alter attribute y type varchar(1);
create table r7(x int, y text, z int); create table d7(z int, check ((row(z, 'a', 1)::r7).y <> 'q')); alter table r7 alter z type text; insert into d7 values (1); alter table r7 drop x; insert into d7 values (2); select * from d7;
-- In one statement, an attribute added before another is retyped.
create table r9(x int, y text); create table i9(z int); create index on i9 (((row(z, z::text)::r9).y)); insert into i9 values (1), (2);
alter table r9 add q int, alter y type varchar;
alter table r9 add g bigint generated always as (x) stored, alter x type bigint;
alter table r9 add h int, alter h type bigint;
select attname, atttypid::regtype from pg_attribute where attrelid = 'r9'::regclass and attnum > 0 order by attnum;
-- The rows are checked with the rights and the path of whoever retypes the attribute, the index is built with the owner's.
create role a57y_type; grant all on schema a57y to a57y_type; create function who(int) returns int language plpgsql immutable as 'begin raise notice ''who(int): %'', current_user; return 1; end';
set role a57y_type; create type ca as (x int, y text); reset role; create table ka(id int, check (who((row(id, 'a')::ca).x) > 0)); create table ia(id int); create index on ia ((who((row(id, 'a')::ca).x))); insert into ka values (1); insert into ia values (1);
set role a57y_type; create function who(bigint) returns int language plpgsql immutable as 'begin raise notice ''who(bigint): %'', current_user; return 1; end';
alter type ca alter attribute x type bigint;
create function helped(text) returns bool language plpgsql immutable as 'begin return helper($1); end'; create function helper(text) returns bool language sql immutable as 'select $1 <> ''q'''; create type cb as (x int, y text); create table kb(id int, check (helped((row(id, 'a')::cb).y))); insert into kb values (1);
alter type cb alter attribute y type varchar;
set search_path = public; alter type a57y.cb alter attribute y type text;
set search_path = a57y, public; reset role;
drop schema a57y cascade; drop owned by a57y_type; drop role a57y_type;
