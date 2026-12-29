-- tests/data/old_partition_keys.tar.gz: made by the build of 46f2184dc7 (catalog format 6), where ALTER TABLE .. ADD COLUMN .. REFERENCES gave a partitioned table a foreign key and its partitions none.
create table f(a int primary key); insert into f values (1); create schema "S";
create table "S".p(id int, k int) partition by range (id); create table p1 partition of "S".p for values from (0) to (10); create table p2 partition of "S".p for values from (10) to (20) partition by range (id); create table p21 partition of p2 for values from (10) to (20);
alter table "S".p add constraint whole foreign key (k) references f; alter table "S".p add column d int constraint gap references f;
create table p3 partition of "S".p for values from (20) to (30); insert into "S".p values (1, 1, 7), (11, 1, 7), (21, 1, 1);
create table fine(id int, d int references f) partition by list (id); create table fine1 partition of fine default;
