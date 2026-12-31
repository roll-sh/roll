create schema a57x; set search_path = a57x;
-- A row of the table written as ROW(t.*) is its columns: indexes, CHECKs and statistics over one are copied to partitions, children and LIKE.
create table t(id int, b text) partition by list (id); create table t1 partition of t for values in (1); create table t2(b text, gone int, id int); alter table t2 drop column gone;
create index i1 on t (id) where row(t.*) is not null; create index i2 on t ((row((t).*, 1) is null)); create index i3 on t (id) where (t.b || 'x') is not null;
alter table t attach partition t2 for values in (2); create table t3 partition of t for values in (3) partition by list (b); create table t31 partition of t3 for values in ('x');
insert into t values (1, 'x'), (2, 'y'), (3, 'x'); update t set b = b || '!' where id < 3; analyze t; select tableoid::regclass, * from t order by 2;
select tablename, indexdef from pg_indexes where schemaname = 'a57x' order by 1, indexname;
alter table t rename b to bb; alter table t add column n int; insert into t values (1, 'z', null); select tablename, indexdef from pg_indexes where schemaname = 'a57x' and tablename in ('t', 't2') order by 1, indexname;
-- The row as a whole can't be another table's.
create index w1 on t (id) where t is not null; create index w2 on t ((t.* is null)); create table p(id int) partition by list (id); create index w3 on p (id) where p is not null; create table p1 partition of p for values in (1); select count(*) from pg_inherits where inhparent = 'p'::regclass;
create table s(id int, b text, constraint k check (row(s.*) is not null)); create index si on s (id) where row(s.*) is not null; create statistics st on (row(s.*)::text), id from s; create statistics sw on (s is null), id from s;
create table s1(z int, like s including all); create table s2(z int) inherits (s); insert into s1 values (1, 2, 'x'); insert into s2 values (1, 'x', 2); insert into s1 values (1, null, null); insert into s2 values (null, null, 2); analyze s1;
select conrelid::regclass, pg_get_constraintdef(oid) from pg_constraint where conname = 'k' order by 1; select tablename, indexdef from pg_indexes where schemaname = 'a57x' and tablename like 's%' order by 1; select pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxnamespace = 'a57x'::regnamespace order by stxname;
create index sw on s (id) where s is not null; create table s3(like s including indexes); create table s4(like s excluding indexes); drop table s cascade;
-- `(address.address).*` is the column's fields, not the row of the table of that name.
create type addr as (street text, city text); create table address(id int, address addr, check (row((address.address).*) is not null)); create index a1 on address (id) where row((address.address).*, 1) is not null; create index a2 on address (id) where row((address).*, address.*) is not null; create index a3 on address (id) where row((a57x.address.address).*) is not null; create statistics sa on (row((address.address).*)::text), id from address;
select indexdef from pg_indexes where schemaname = 'a57x' and tablename = 'address' order by indexname; select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'address'::regclass; insert into address values (null, row('a', 'b')); insert into address values (1, row('a', null)); create table address2(like address including all); insert into address2 values (null, row('a', 'b')); insert into address2 values (1, row('a', null));
-- OLD's and NEW's tableoid is the partition's.
create table g(id int, a int, v oid) partition by list (id); create table g1(a int, v oid, id int); alter table g attach partition g1 for values in (1); create table g2 partition of g for values in (2) partition by list (a); create table g21 partition of g2 default;
create function tg() returns trigger language plpgsql as $$ begin raise notice '% % on %', tg_name, tg_op, tg_table_name; return null; end $$;
create trigger t_new after insert on g for each row when (new.tableoid = 'g1'::regclass) execute function tg(); create trigger t_not after insert on g for each row when (new.tableoid <> 'g'::regclass) execute function tg();
create trigger t_old after update on g for each row when (old.tableoid = new.tableoid and new.tableoid = 'g21'::regclass) execute function tg(); create trigger t_del after delete on g for each row when (old.tableoid::regclass::text = 'g1') execute function tg(); create trigger t_const after insert on g for each row when ('g'::regclass <> new.tableoid and 'g'::regclass::oid = 'g'::regclass) execute function tg();
insert into g values (1, 1); insert into g values (2, 2); insert into g1(id, a) values (1, 5); update g set a = a + 1 where id = 2; delete from g where id = 1;
select count(*) from pg_trigger where tgname = 't_new';
set client_min_messages = warning; drop schema a57x cascade;
