-- A partitioned table's row trigger on its partitions: OLD and NEW in its condition are rows of the partitioned table, whatever order the partition has its columns in.
create schema a57t; set search_path = a57t, public;
create function tf() returns trigger language plpgsql as 'begin raise notice ''% % on %: %'', tg_name, tg_op, tg_table_name, new; return new; end';
create table t(a int, b text, v int generated always as (a * 10) virtual) partition by list (a);
create table t1 partition of t for values in (1); create table t2(junk int, b text, v int generated always as (a * 100) virtual, a int); alter table t2 drop junk; alter table t attach partition t2 for values in (2);
create table t3 partition of t for values in (3, 4) partition by list (a); create table t33 partition of t3 for values in (3);
create function big(t) returns bool language sql immutable as 'select $1::text like ''%n%'''; create function named(t) returns bool language plpgsql immutable as 'begin return $1::text like ''%k%''; end';
create trigger changed after update on t for each row when (old.* is distinct from new.*) execute function tf();
create trigger equal after update on t for each row when (old is not distinct from new) execute function tf();
create trigger whole after insert on t for each row when (row(new.*)::text like '%k%') execute function tf();
create trigger asrow after insert on t for each row when (big(new) and named(new)) execute function tf();
create trigger plain after insert on t for each row when (new.v >= 100) execute function tf();
create trigger cast_to after update on t for each row when ((new)::t = (old)::t or row(new.*)::text like '%field%') execute function tf();
insert into t(a, b) values (1, 'x'), (2, 'k'), (3, 'nice');
update t set b = 'z';
update t set b = 'z';
update t set b = 'field' where a = 2;
insert into t2(b, a) values ('knk', 2); insert into t33(a, b) values (3, 'nk');
-- Attached, and made, after the triggers.
create table t4(b text, a int, v int generated always as (a) virtual); alter table t3 attach partition t4 for values in (4); create table t5 partition of t default;
insert into t(a, b) values (4, 'nk'), (5, 'nk'); update t set b = b || '!' where a > 3;
-- A column that is renamed, added, dropped.
alter table t rename b to bb; insert into t(a, bb) values (2, 'kk'), (4, 'kk'); update t set bb = 'r' where a = 4;
alter table t add c int; insert into t(a, bb, c) values (2, 'k', 1); update t set c = 2 where a = 2;
drop trigger plain on t; drop trigger asrow on t; drop function big(t); alter table t drop c; update t set bb = 's' where a = 1;
select tgrelid::regclass, tgname, pg_get_triggerdef(oid) from pg_trigger where tgname in ('changed') and tgrelid in ('t'::regclass) order by 1;
alter table t detach partition t2; update t2 set b = 'alone' where a = 2;
update t2 set bb = 'alone' where a = 2; select count(*) from pg_trigger where tgrelid = 't2'::regclass;
set client_min_messages = warning; drop schema a57t cascade;
