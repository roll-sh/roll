-- A partition's foreign key as it is detached and attached: which triggers it has, that no two share an oid, that who was disabled
-- stays so, and what the key then checks (agent 375; found by rv-a375-6).
set client_min_messages = warning;
create table pk(a int primary key); create table fk(a int constraint k references pk) partition by list(a); create table other(a int); create function tf() returns trigger language plpgsql as 'begin return new; end';
create view trg as select t.tgrelid::regclass::text as rel, p.proname, t.tgenabled, t.tgparentid<>0 as child, c.conrelid::regclass::text as con from pg_trigger t join pg_proc p on p.oid=t.tgfoid left join pg_constraint c on c.oid=t.tgconstraint where t.tgisinternal;
create view dup as select count(*) as shared from (select oid from pg_trigger group by oid having count(*)>1) x;
insert into pk values (1);
-- copy, disabled, detached
create table fk1 partition of fk default;
create trigger t1 before insert on other for each row execute function tf(); create trigger t2 before insert on other for each row execute function tf(); create trigger t3 before insert on other for each row execute function tf(); create trigger t4 before insert on other for each row execute function tf();
alter table fk1 disable trigger all;
select * from trg order by 1,2,5; insert into fk1 values (5); delete from fk1;
alter table fk detach partition fk1;
select * from trg order by 1,2,5; select * from dup;
insert into fk1 values (5); delete from fk1;
insert into fk1 values (1); delete from pk; delete from fk1; delete from pk; insert into pk values (1);
alter table fk1 enable trigger all; insert into fk1 values (5); insert into fk1 values (1); delete from pk; update pk set a=2; delete from fk1;
drop trigger t1 on other; drop trigger t2 on other; drop trigger t3 on other; drop trigger t4 on other;
-- own key, disabled, attached
create table o2(a int constraint k2 references pk); create table keep2 as select oid, tgname from pg_trigger where tgrelid='o2'::regclass;
alter table o2 disable trigger all; select * from trg order by 1,2,5;
alter table fk attach partition o2 for values in (1,5);
select * from trg order by 1,2,5; select count(*) as same_name from pg_trigger t join keep2 using (oid, tgname) where tgrelid='o2'::regclass;
insert into o2 values (5); delete from o2;
alter table fk detach partition o2; select * from trg order by 1,2,5; select * from dup; select count(*) as same_name from pg_trigger t join keep2 using (oid, tgname) where tgrelid='o2'::regclass;
insert into o2 values (5); delete from o2;
-- sub-partitioned, and a partitioned referenced table
create table s(a int) partition by list(a); create table s1 partition of s for values in (7); alter table fk attach partition s for values in (7); create trigger u1 before insert on other for each row execute function tf(); create trigger u2 before insert on other for each row execute function tf(); create trigger u3 before insert on other for each row execute function tf(); create trigger u4 before insert on other for each row execute function tf();
alter table s1 disable trigger all; alter table fk detach partition s; select * from trg where rel in ('s','s1') or con in ('s','s1') order by 1,2,5; select * from dup; insert into s values (7);
alter table s1 enable trigger all; insert into s values (7);
create table pp(a int primary key) partition by list(a); create table pp1 partition of pp for values in (1); create table f(a int references pp) partition by list(a); create table f1 partition of f default; create trigger v1 before insert on other for each row execute function tf(); create trigger v2 before insert on other for each row execute function tf(); create trigger v3 before insert on other for each row execute function tf();
alter table f detach partition f1; select * from dup; select * from trg where rel in ('f','f1','pp','pp1') order by 1,2,5,3,4; insert into f1 values (9); insert into pp values (1); insert into f1 values (1); delete from pp; drop table f1; select * from dup;
drop table other; drop function tf();
-- a key of the partition's own that refers to a partitioned table
create table qp(a int primary key) partition by list(a); create table qp1 partition of qp for values in (1); create table qp2 partition of qp for values in (2);
create table g(a int) partition by list(a); create table g1(a int constraint own references qp on delete cascade); alter table g attach partition g1 default;
create view cons as select conname, conrelid::regclass::text as rel, confrelid::regclass::text as ref, (select conname from pg_constraint p where p.oid=c.conparentid) as parent, coninhcount, conislocal from pg_constraint c where contype='f' order by 1,2,3;
select * from cons; select count(*) from pg_trigger where tgisinternal;
alter table g detach partition g1;
select * from cons; select count(*) from pg_trigger where tgisinternal;
insert into qp values (1); insert into g1 values (1); delete from qp1; select count(*) from g1; insert into g1 values (2);
alter table g1 drop constraint own; select * from cons;
-- detached and attached again, twice
create table h(a int constraint hk references pk) partition by list(a); create table h1 partition of h for values in (1,9);
alter table h detach partition h1; alter table h attach partition h1 for values in (1,9); alter table h1 disable trigger all; alter table h detach partition h1; alter table h attach partition h1 for values in (1,9);
select * from trg where rel like 'h%' or con like 'h%' order by 1,2,5; insert into h values (9); alter table h1 enable trigger all; insert into h values (9); select * from dup;
alter table h drop constraint hk; select * from trg where rel like 'h%' or con like 'h%' order by 1,2,5; insert into h values (9);
-- a partition made while its parent key's triggers are disabled: its own aren't, nor are they once it is detached
create table spk(a int primary key); insert into spk values (1),(2);
create table sf(a int constraint sk references spk) partition by list(a);
alter table spk disable trigger all; alter table sf disable trigger all;
create table sf1 partition of sf for values in (1);
alter table spk enable trigger all; alter table sf enable trigger all;
create table sf2 partition of sf for values in (2);
select * from trg where rel in ('spk','sf','sf1','sf2') order by 1,2,5,3,4;
alter table sf detach partition sf1;
select * from trg where rel in ('spk','sf','sf1','sf2') order by 1,2,5,3,4;
insert into sf1 values (1); delete from spk where a=1; insert into sf1 values (7);
select count(*) as dangling from sf1 where a not in (select a from spk);
-- the partitioned table's key made again from a disabled one, for a new partition of the table referred to
create table qpk(a int primary key) partition by list(a); create table qpk1 partition of qpk for values in (1); insert into qpk values (1);
create table qf(a int constraint qk references qpk) partition by list(a); create table qf1 partition of qf default;
alter table qpk disable trigger all; alter table qf disable trigger all;
create table qpk2 partition of qpk for values in (2); insert into qpk values (2);
select * from trg where rel like 'q%' and rel not in ('qp','qp1','qp2') order by 1,2,5,3,4;
alter table qpk enable trigger all; alter table qf enable trigger all;
alter table qf detach partition qf1; insert into qf1 values (1),(2); delete from qpk where a=2; delete from qpk where a=1; insert into qf1 values (3);
-- a deferred check waits through DETACH and ATTACH
create table dpk(a int primary key); insert into dpk values (1),(2);
create table df(a int constraint dk references dpk deferrable initially deferred) partition by list(a); create table df1 partition of df default;
begin; insert into df1 values (77); alter table df detach partition df1; commit;
select count(*) from df1; select relispartition from pg_class where relname='df1';
begin; insert into df values (77); alter table df detach partition df1; set constraints all immediate; rollback;
insert into df1 values (1);
begin; update df1 set a=77; alter table df detach partition df1; commit;
begin; insert into df1 values (77); savepoint s; alter table df detach partition df1; rollback to s; commit;
begin; savepoint s; insert into df1 values (77); alter table df detach partition df1; release s; commit;
begin; insert into df1 values (77); alter table df detach partition df1; alter table df attach partition df1 default; commit;
begin; insert into df1 values (2); alter table df detach partition df1; commit;
select * from df1 order by 1;
begin; insert into df1 values (78); alter table df attach partition df1 default; commit;
begin; delete from dpk where a=1; alter table df attach partition df1 default; commit;
select a from dpk order by 1; select * from df1 order by 1; select relispartition from pg_class where relname='df1';
-- keys that aren't enforced
create table npk(a int primary key); insert into npk values (1);
create table nf(a int constraint nk references npk not enforced) partition by list(a); create table nf1(a int constraint own references npk);
alter table npk disable trigger all; alter table nf1 alter constraint own not enforced; alter table npk enable trigger all;
alter table nf attach partition nf1 default; alter table nf alter constraint nk enforced;
select * from trg where rel in ('npk','nf','nf1') order by 1,2,5,3,4;
insert into nf1 values (77);
create table e1(a int constraint ek references npk); alter table e1 disable trigger all;
alter table e1 alter constraint ek enforced; select * from trg where rel='e1' order by 1,2;
alter table e1 alter constraint ek not enforced; alter table e1 alter constraint ek enforced; select * from trg where rel='e1' order by 1,2;
insert into e1 values (77);
create table e2(a int, b int constraint ek2 references npk not enforced) partition by list(a); create table e21 partition of e2 default;
create table oth(a int); alter table e2 alter b type bigint;
create trigger w1 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w2 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w3 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w4 before insert on oth for each statement execute function suppress_redundant_updates_trigger();
create table e3(a int constraint ek3 references npk not enforced); alter table e3 alter a type bigint;
create trigger w5 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w6 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w7 before insert on oth for each statement execute function suppress_redundant_updates_trigger(); create trigger w8 before insert on oth for each statement execute function suppress_redundant_updates_trigger();
alter table e3 alter constraint ek3 enforced; select * from dup; insert into e3 values (77);
alter table e2 alter constraint ek2 enforced; select * from dup; alter table e2 detach partition e21; select * from dup;
insert into e2 values (1, 77); insert into e21 values (1, 77); insert into e21 values (1, 1); delete from npk where a=1;
drop table oth;
-- the table referred to had its triggers disabled as the key was attached
create table apk(a int primary key); insert into apk values (1); create table af(a int constraint ak references apk) partition by list(a); create table af1(a int constraint ak references apk);
alter table apk disable trigger all; alter table af attach partition af1 default; alter table apk enable trigger all; alter table af detach partition af1;
select * from trg where rel in ('apk','af','af1') order by 1,2,5,3,4; insert into af1 values (1); delete from apk; select * from dup;
-- a key made again by ALTER TYPE has new triggers, that are enabled
create table tpk(a int primary key); insert into tpk values (1);
create table tc(a int constraint tk references tpk); create table tp(a int, b int constraint tpk2 references tpk) partition by list(a); create table tp1(a int, b int constraint tpk2 references tpk); alter table tp attach partition tp1 default;
alter table tc disable trigger all; alter table tp disable trigger all; alter table tpk disable trigger all; select rel, tgenabled, count(*) from trg where rel in ('tc','tp','tp1','tpk') group by 1,2 order by 1,2;
alter table tc alter a type bigint; alter table tp alter b type bigint; select * from trg where rel in ('tc','tp','tp1','tpk') order by 1,2,5,3,4; select * from dup;
insert into tc values (77); insert into tp values (1, 77); insert into tc values (1); insert into tp values (1, 1); delete from tpk;
alter table tc disable trigger all; alter table tp disable trigger all; alter table tpk disable trigger all;
alter table tpk alter a type bigint; select rel, tgenabled, count(*) from trg where rel in ('tc','tp','tp1','tpk') group by 1,2 order by 1,2; alter table tp detach partition tp1; select * from dup;
insert into tp1 values (1, 77); insert into tc values (77); delete from tpk;
create table u(a int unique deferrable); alter table u disable trigger all; select rel, proname, tgenabled from trg where rel='u'; alter table u alter a type bigint; select rel, proname, tgenabled from trg where rel='u';
