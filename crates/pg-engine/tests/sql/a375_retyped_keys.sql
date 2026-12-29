-- ALTER TABLE .. ALTER .. TYPE makes the foreign keys over the column anew, on either side: their rows are checked again, at the
-- end, unless neither table is rewritten and the values compare as before; and who does it must still be allowed to refer to the
-- table (agent 375). USING could leave rows without a parent.
set client_min_messages = error;
create function bad(t text, r text) returns bigint language plpgsql as $$ declare n bigint; begin execute format('select count(*) from %s c where a is not null and not exists (select 1 from %s p where p.a::text=c.a::text)', t, r) into n; return n; end $$;
create view keys as select conname, conrelid::regclass::text t, convalidated v, conenforced e from pg_constraint where contype='f' order by 2,1;
create table pk(a int primary key); insert into pk values (1),(2);
-- child retyped
create table c(a int constraint k references pk); alter table c disable trigger all; insert into c values (77); alter table c enable trigger all;
alter table c alter a type bigint; select bad('c','pk'); select * from keys;
alter table c alter a type int; alter table c alter a type numeric; alter table c alter a type smallint using 1; select * from c; alter table c alter a type smallint using 77;
-- parent retyped
create table c2(a int constraint k2 references pk); alter table c2 disable trigger all; insert into c2 values (78); alter table c2 enable trigger all;
alter table pk alter a type bigint; select bad('c2','pk'); delete from c2; alter table pk alter a type bigint; select * from keys;
-- not valid, not enforced
create table c3(a int); insert into c3 values (79); alter table c3 add constraint k3 foreign key (a) references pk not valid; alter table c3 alter a type bigint; select * from keys where t='c3';
create table c4(a int constraint k4 references pk not enforced); insert into c4 values (80); alter table c4 alter a type bigint; select * from keys where t='c4';
-- nothing changes: varchar
create table vpk(a varchar(10) primary key); insert into vpk values ('x'); create table vc(a varchar(10) constraint vk references vpk); alter table vc disable trigger all; insert into vc values ('bad'); alter table vc enable trigger all;
alter table vc alter a type varchar(20); alter table vc alter a type text; alter table vc alter a type varchar(5); alter table vc alter a type varchar(3) using a; alter table vc alter a type varchar(20) collate "C"; alter table vpk alter a type text; alter table vc alter a type char(8); select * from keys where t='vc';
-- another column only
create table c5(a int constraint k5 references pk, b int); alter table c5 disable trigger all; insert into c5 values (81,1); alter table c5 enable trigger all; alter table c5 alter b type bigint; select bad('c5','pk');
-- USING makes good rows bad, and bad ones good
create table c6(a int constraint k6 references pk); insert into c6 values (1); alter table c6 alter a type int using a+100; alter table c6 alter a type bigint using a+100; alter table c6 alter a type int using a+1; select * from c6;
create table c7(a int constraint k7 references pk); alter table c7 disable trigger all; insert into c7 values (90); alter table c7 alter a type bigint using a-89; select * from c7;
-- the parents values change
create table p8(a int primary key); insert into p8 values (1),(2); create table c8(a int constraint k8 references p8 on delete cascade); insert into c8 values (1); alter table p8 alter a type bigint using a+10; alter table p8 alter a type int using a+10; select * from p8; select * from c8;
-- self
create table s(i int primary key, a int constraint sk references s); insert into s values (1,1),(2,1); alter table s disable trigger all; insert into s values (3,9); alter table s enable trigger all; alter table s alter i type bigint; alter table s alter a type bigint; alter table s alter i type bigint, alter a type bigint; select count(*) from s;
-- partitions
create table fk(a int constraint pk1 references pk, b int) partition by list(b); create table f1 partition of fk for values in (1); create table f2 partition of fk for values in (2); insert into fk values (1,1),(2,2); alter table f2 disable trigger all; insert into f2 values (91,2); alter table f2 enable trigger all;
alter table fk alter a type bigint; select bad('fk','pk'); delete from fk where a=91; alter table fk alter a type bigint; select * from keys where t in ('fk','f1','f2');
create table pp(a int primary key) partition by range(a); create table pp1 partition of pp for values from (0) to (10); create table pp2 partition of pp for values from (10) to (20); insert into pp values (1),(11); create table r(a int constraint rk references pp); insert into r values (1),(11); alter table r alter a type bigint; alter table r disable trigger all; insert into r values (5); alter table r enable trigger all; alter table r alter a type int; select count(*) from r;
-- composite, match full, null
create table mp(a int, b int, primary key(a,b)); insert into mp values (1,1); create table mc(a int, b int, constraint mk foreign key(a,b) references mp match full); alter table mc disable trigger all; insert into mc values (1,null); alter table mc enable trigger all; alter table mc alter a type bigint; alter table mc alter b type bigint; delete from mc; create table ms(a int, b int, constraint msk foreign key(a,b) references mp); insert into ms values (1,null),(null,7); alter table ms alter a type bigint; select count(*) from ms;
-- rights: the owner of the child cannot read the parent
create role a375_rk; create table ap(a int primary key); insert into ap values (1); create table ac(a int constraint ak references ap); insert into ac values (1); alter table ac owner to a375_rk; set role a375_rk; alter table ac alter a type bigint; reset role; select * from keys where t='ac';
-- set data type with a rewrite of nothing
create table g(a int constraint gk references pk); alter table g disable trigger all; insert into g values (95); alter table g alter a type int; alter table g alter a type oid; select * from keys where t='g'; alter table g add column z int default random(); alter table g alter column a set not null;
-- more: two in one command, checks, domains, collations, and types that need no rewrite
create table k(a int check (a<10), b int); insert into k values (1,1); alter table k alter a type bigint using a+100; alter table k alter a type int using a+100, alter b type bigint; select * from k;
create table d(a int); create domain dd as int check (value<10); insert into d values (5); alter table d alter a type dd using a+100;
create table pa(a int, b int) partition by list(b); create table pa1 partition of pa for values in (1); alter table pa1 add check (a<10); insert into pa values (1,1); alter table pa alter a type bigint using a+100;
create table inh(a int check (a<10)); create table inh1() inherits(inh); insert into inh1 values (1); alter table inh alter a type bigint using a+100; select * from inh;
create table w(a int primary key); insert into w values (1),(2); create table wc(a int references w); insert into wc values (1),(2);
begin; alter table w alter a type bigint using 3-a; select * from w order by 1; rollback; alter table w alter a type bigint using a*2; alter table wc alter a type bigint using a*1; alter table w add column z int, alter a type bigint using a+5; alter table wc alter a type bigint using a+5, drop constraint wc_a_fkey; select * from wc;
create table m1(a int primary key, b int unique); create table m2(x int references m1(a), y int references m1(b)); insert into m1 values (1,2); insert into m2 values (1,2); alter table m1 alter a type bigint using a+1, alter b type bigint; alter table m2 alter x type bigint using x+1, alter y type bigint; alter table m2 alter y type bigint using y+1; select * from m2;
create table ck(a int references w, check (a>0)); insert into ck values (1); alter table ck alter a type int using -a;
create table n1(a numeric(5,2) primary key); create table n2(a numeric(5,2) constraint nk references n1); alter table n2 disable trigger all; insert into n2 values (7); alter table n2 enable trigger all; alter table n2 alter a type numeric(9,2); alter table n2 alter a type numeric(9,3); alter table n2 alter a type numeric; alter table n1 alter a type numeric(9,2);
create table tt1(a timestamp primary key); create table tt2(a timestamp constraint tk references tt1); alter table tt2 disable trigger all; insert into tt2 values ('2020-01-01'); set timezone='UTC'; alter table tt2 alter a type timestamptz; reset timezone; alter table tt2 alter a type timestamptz; alter table tt2 alter a type timestamp(0);
create collation ci (provider=icu, locale='und-u-ks-level2', deterministic=false); create table l1(a text collate ci primary key); insert into l1 values ('A'); create table l2(a text collate ci constraint lk references l1); insert into l2 values ('a'); alter table l1 alter a type text collate "C"; alter table l2 alter a type text collate "C"; alter table l1 alter a type varchar collate ci;
-- a typed table's column by its type
create type ct as (a int, b int); create table cp(a int primary key); insert into cp values (1); create table ctt of ct; alter table ctt add constraint ctk foreign key (a) references cp; insert into ctt values (1, 1);
alter table ctt disable trigger all; insert into ctt values (9, 9); alter table ctt enable trigger all;
alter type ct alter attribute a type bigint cascade; alter type ct alter attribute b type bigint cascade; delete from ctt where a = 9; alter type ct alter attribute a type bigint cascade; select * from ctt;
-- the order: the rewrite and its CHECKs come first
create table oo(a int constraint ook references cp, check (a < 50)); insert into oo values (1); alter table oo alter a type bigint using a + 100; alter table oo alter a type bigint using a + 10; alter table oo alter a type bigint using a + 0; select * from oo;
-- in a transaction, and undone
begin; savepoint x; alter table oo alter a type int using a + 1; rollback to x; insert into cp values (2); alter table oo alter a type int using a + 1; delete from cp where a = 2; rollback; begin; insert into cp values (2); alter table oo alter a type int using a + 1; commit; select * from oo; delete from cp where a = 2;
drop table ac; drop role a375_rk;
-- the other table is locked as the altered one is
create table kp(a int primary key, b varchar(5) unique); create table kc(a int references kp, b varchar(5) references kp(b), c int); create table kn(a int);
create view held as select relation::regclass as rel from pg_locks where pid = pg_backend_pid() and mode = 'AccessExclusiveLock' and relation in ('kp'::regclass, 'kc'::regclass, 'kn'::regclass) order by 1;
begin; alter table kc alter a type bigint; select * from held; rollback; begin; alter table kp alter a type bigint; select * from held; rollback; begin; alter table kp alter b type varchar(9); select * from held; rollback; begin; alter table kc alter c type bigint; select * from held; rollback;
