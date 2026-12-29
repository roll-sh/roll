-- An exclusion constraint, or a key WITHOUT OVERLAPS, added to a partitioned table is its partitions' too: none had it, and rows that conflict came in.
set client_min_messages = warning;
create extension if not exists btree_gist;
create function a375px_show(t text) returns table (rel text, con text, typ "char", under boolean, idx text, valid boolean) language sql as $$
  select conrelid::regclass::text, conname::text, contype, conparentid <> 0, pg_get_indexdef(conindid), i.indisvalid from pg_constraint join pg_index i on i.indexrelid = conindid
  where conrelid in (select relid from pg_partition_tree(t::regclass)) order by conrelid::regclass::text, conname $$;
create table a375px_p (k int, n int) partition by range (k);
create table a375px_p1 partition of a375px_p for values from (0) to (10);
create table a375px_p2 partition of a375px_p for values from (10) to (20) partition by range (k);
create table a375px_p21 partition of a375px_p2 for values from (10) to (15);
insert into a375px_p values (1, 1), (11, 1);
alter table a375px_p add constraint a375px_u exclude using btree (k with =);
select * from a375px_show('a375px_p');
insert into a375px_p values (1, 2);
insert into a375px_p1 values (1, 2);
insert into a375px_p21 values (11, 2);
insert into a375px_p values (2, 2), (12, 2);
create table a375px_p3 partition of a375px_p for values from (20) to (30);
insert into a375px_p values (21, 1);
insert into a375px_p values (21, 1);
alter table a375px_p1 drop constraint a375px_p1_k_excl;
alter table a375px_p drop constraint a375px_u;
select * from a375px_show('a375px_p');
insert into a375px_p values (1, 3);
-- the rows that are there are checked
alter table a375px_p add exclude using btree (k with =);
alter table a375px_p add exclude using btree (k with =) where (n < 3);
alter table a375px_p add constraint a375px_g exclude using gist (k with =, int4range(n, n + 1) with &&);
select * from a375px_show('a375px_p');
insert into a375px_p values (1, 3);
-- one that a partition has is taken
create table a375px_o (k int) partition by list (k);
create table a375px_o1 partition of a375px_o for values in (1, 2);
alter table a375px_o1 add constraint a375px_mine exclude using btree (k with =);
alter table a375px_o add constraint a375px_all exclude using btree (k with =) deferrable initially deferred;
select * from a375px_show('a375px_o');
alter table only a375px_o add constraint a375px_only exclude using btree (k with =);
select * from a375px_show('a375px_o');
begin; insert into a375px_o values (1), (1); commit;
-- WITHOUT OVERLAPS
create table a375px_w (id int, d daterange) partition by list (id);
create table a375px_w1 partition of a375px_w for values in (1);
insert into a375px_w values (1, '[2026-01-01,2026-02-01)');
alter table a375px_w add constraint a375px_wk primary key (id, d without overlaps);
select * from a375px_show('a375px_w');
insert into a375px_w values (1, '[2026-01-15,2026-01-16)');
insert into a375px_w1 values (1, '[2026-01-15,2026-01-16)');
insert into a375px_w1 values (1, null);
alter table a375px_w drop constraint a375px_wk;
alter table a375px_w add constraint a375px_wu unique (id, d without overlaps);
insert into a375px_w1 values (1, '[2026-01-15,2026-01-16)');
-- a table that is attached has its rows checked
create table a375px_o3 (k int);
insert into a375px_o3 values (3), (3);
alter table a375px_o attach partition a375px_o3 for values in (3);
delete from a375px_o3;
insert into a375px_o3 values (3);
alter table a375px_o attach partition a375px_o3 for values in (3);
insert into a375px_o values (3);
create table a375px_w2 (id int, d daterange);
insert into a375px_w2 values (2, '[2026-01-01,2026-02-01)'), (2, '[2026-01-15,2026-01-16)');
alter table a375px_w attach partition a375px_w2 for values in (2);
alter table a375px_w drop constraint a375px_wu;
alter table a375px_w attach partition a375px_w2 for values in (2);
alter table a375px_w add constraint a375px_wu unique (id, d without overlaps);
drop table a375px_p, a375px_o, a375px_w;
drop function a375px_show;
