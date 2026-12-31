-- tests/data/old_partition_keys.tar.gz: made by the build of 46f2184dc7 (catalog format 6), where ALTER TABLE .. ADD COLUMN .. REFERENCES gave a partitioned table a foreign key and its partitions none.
create table f(a int primary key); insert into f values (1); create schema "S";
create table "S".p(id int, k int) partition by range (id); create table p1 partition of "S".p for values from (0) to (10); create table p2 partition of "S".p for values from (10) to (20) partition by range (id); create table p21 partition of p2 for values from (10) to (20);
alter table "S".p add constraint whole foreign key (k) references f; alter table "S".p add column d int constraint gap references f;
create table p3 partition of "S".p for values from (20) to (30); insert into "S".p values (1, 1, 7), (11, 1, 7), (21, 1, 1);
create table fine(id int, d int references f) partition by list (id); create table fine1 partition of fine default;
create table r(a int primary key) partition by range (a); create table r1 partition of r for values from (0) to (10); create table r2 partition of r for values from (10) to (20); insert into r values (1), (11);
create table whole(id int, d int references r) partition by range (id); create table whole1 partition of whole for values from (0) to (10); create table whole2 partition of whole for values from (10) to (20); insert into whole values (1, 1), (11, 11);
create table later(id int, d int) partition by range (id); create table later1 partition of later for values from (0) to (10); alter table later add foreign key (d) references r;
create table own(id int primary key, up int references own) partition by range (id); create table own1 partition of own for values from (0) to (10); create table own2 partition of own for values from (10) to (20); insert into own values (1, null), (11, 1);
create table odd(id int) partition by range (id); create table odd1 partition of odd for values from (0) to (10); alter table odd add column d int constraint "k = 1" references r;
