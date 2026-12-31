-- CREATE INDEX on a partitioned table asks each partition that gets a new index whether it is in use; NO INHERIT looks for the parent
create table iu(k int, x int) partition by list (k); create table iu1 partition of iu default; alter table iu1 add constraint iuk unique (x) deferrable initially deferred; create index on iu1(k); insert into iu values (1, 1);
begin; insert into iu values (2, 1); create index on iu(k); rollback;
begin; insert into iu values (2, 1); create index on iu(k, x); rollback;
begin; insert into iu values (2, 1); create unique index on iu(k, x); rollback;
begin; insert into iu values (2, 1); alter table iu add unique (k, x); rollback;
begin; insert into iu values (2, 2); create index on iu(k, x); commit;
create table ip(k int); alter table iu no inherit iu; alter table iu no inherit ip; alter table ip no inherit iu; alter table ip no inherit ip; alter table iu1 no inherit iu; alter table iu inherit ip;
drop table iu, ip;
