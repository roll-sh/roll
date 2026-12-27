-- an exclusion constraint by SP-GiST compares text by its bytes, whatever the column's collation is
create collation ci(provider=icu,locale='und-u-ks-level2',deterministic=false);
create table a(id int, x text collate ci, exclude using spgist (x with =));
insert into a values (1, 'A'), (2, 'a'); insert into a values (3, 'b'); insert into a values (4, 'B');
insert into a values (5, 'a'); insert into a values (6, 'c'), (7, 'C'), (8, 'c'); insert into a select g, chr(96 + g) from generate_series(9, 20) g; insert into a select g, chr(96 + g) from generate_series(1, 5) g;
update a set x = 'B' where id = 3; update a set x = 'D' where id = 3; update a set x = 'a' where id = 1;
insert into a values (9, 'A') on conflict do nothing; insert into a values (9, 'aa') on conflict do nothing;
select id, x from a order by id;
create table b(x text collate ci); insert into b values ('A'), ('a'), ('b');
alter table b add constraint bx exclude using spgist (x with =); insert into b values ('A'); insert into b values ('B');
alter table b drop constraint bx; insert into b values ('A'); alter table b add constraint bx exclude using spgist (x with =);
delete from b; insert into b values ('A'), ('a'); alter table b add constraint bg exclude using btree (x with =);
create table c(x text, exclude using spgist (x collate ci with =) deferrable initially deferred); begin; insert into c values ('A'), ('a'); commit; begin; insert into c values ('a'); commit;
create table d(x text collate ci) partition by list (x); create table d1 partition of d for values in ('a'); alter table d add exclude using spgist (x with =); insert into d values ('A'); insert into d values ('a'); insert into d values ('a');
create table e(x text collate "C", exclude using spgist (x with =)); insert into e values ('A'), ('a'); alter table e alter x type text collate ci; insert into e values ('A');
drop table a, b, c, d, e; drop collation ci;
