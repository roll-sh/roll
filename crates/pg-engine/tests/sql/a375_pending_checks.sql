-- While checks of its rows wait for COMMIT a table isn't altered, dropped or indexed, nor by a command on the table that it is a
-- partition or a child of: a rewrite lost the check, and the key was valid with a row without a parent (agent 375; rv-a375-7).
set client_min_messages = error;
create table pk(a int primary key, z int); insert into pk values (1),(2);
create table fk(a int constraint k references pk deferrable initially deferred, b int) partition by list(b); create table f1 partition of fk for values in (1); create table f2 partition of fk for values in (2);
alter table fk add constraint nv check (b < 9) not valid; create table i0(a int primary key); create table i1(b int) inherits (i0); alter table i1 add constraint ik foreign key (a) references pk deferrable initially deferred;
create type ct as (a int); create table tt of ct; alter table tt add constraint tk foreign key (a) references pk deferrable initially deferred;
create table c(a int constraint ck references pk deferrable initially deferred);
begin; insert into f1 values (77, 1); alter table fk alter a type bigint; commit;
begin; insert into f1 values (77, 1); alter table fk add column q int default random(); commit;
begin; insert into f1 values (77, 1); alter table fk add column q int; commit;
begin; insert into f1 values (77, 1); alter table fk alter a set not null; commit;
begin; insert into f1 values (77, 1); alter table fk alter a set default 5; commit;
begin; insert into f1 values (77, 1); create index on fk(a); commit;
begin; insert into f1 values (77, 1); drop table f1; commit;
begin; insert into f1 values (77, 1); drop table fk; commit;
begin; insert into f1 values (77, 1); alter table pk alter a type bigint; commit;
begin; insert into f1 values (77, 1); alter table f2 alter b set not null; commit;
begin; insert into f1 values (77, 1); create index on f2(a); commit;
-- (what doesn't change the partitions is done, and the check comes at COMMIT)
begin; insert into f1 values (77, 1); alter table fk alter constraint k deferrable; commit;
begin; insert into f1 values (77, 1); alter table fk disable trigger all; commit;
begin; insert into f1 values (77, 1); alter table fk alter b drop not null; commit;
begin; insert into f1 values (77, 1); alter table fk drop column b; commit;
begin; insert into f1 values (77, 1); alter table fk add constraint u unique (b, a); commit;
begin; insert into f1 values (77, 1); alter table fk validate constraint nv; commit;
begin; insert into i1 values (77); alter table i0 alter a type bigint; commit;
begin; insert into i1 values (77); alter table i0 add column q int default 5; commit;
begin; insert into i1 values (77); alter table only i0 alter a set default 5; commit;
begin; insert into i1 values (77); alter table i0 add check (a <> 5) no inherit; commit;
begin; insert into tt values (77); alter type ct alter attribute a type bigint cascade; commit;
begin; insert into tt values (77); alter type ct add attribute q int cascade; commit;
begin; insert into c values (77); drop table c; commit;
begin; insert into c values (77); drop table pk cascade; rollback;
begin; insert into c values (77); alter table pk alter a type bigint; commit;
begin; delete from pk where a = 1; drop table pk cascade; commit;
select (select count(*) from fk) + (select count(*) from i1) + (select count(*) from tt) + (select count(*) from c) as rows, (select count(*) from pk) as pk;
-- checked before, they are done with
begin; insert into f1 values (1, 1); set constraints all immediate; alter table fk add column q int default random(); create index on fk(a); commit; select a, b from fk;
begin; insert into f1 values (2, 1); commit; drop table fk; drop table pk cascade;
