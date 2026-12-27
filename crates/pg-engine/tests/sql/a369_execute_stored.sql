-- EXECUTE on the functions a table's stored expressions call, of whoever writes: a default and a domain ask as the statement starts, a check, an index, a partition key and a WHEN with the first row.
create role a369e_ow; create role a369e_wr; create role a369e_cr; create schema a369e_s authorization a369e_ow; grant usage on schema a369e_s to a369e_wr, a369e_cr; grant create on schema public to a369e_ow; set role a369e_ow;
create function a369e_s.f(int) returns int language plpgsql immutable as 'begin return $1; end'; create function a369e_s.d() returns int language sql stable as 'select 1'; create type a369e_s.k as enum ('a');
create table a369e_s.chk(i int check (a369e_s.f(i) > 0), z int); create table a369e_s.def(i int, d int default a369e_s.d()); create table a369e_s.ix(i int, z int); create index on a369e_s.ix (a369e_s.f(i)); create table a369e_s.pred(i int, z int); create index on a369e_s.pred (i) where a369e_s.f(i) > 0; create table a369e_s.part(i int, z int) partition by range (a369e_s.f(i)); create table a369e_s.part1 partition of a369e_s.part for values from (0) to (100); create domain a369e_s.dm as int check (a369e_s.f(value) > 0); create table a369e_s.dom(i a369e_s.dm, z int); create table a369e_s.trg(i int, z int); create function a369e_s.tr() returns trigger language plpgsql as 'begin return new; end'; create trigger t before insert or update on a369e_s.trg for each row when (a369e_s.f(new.i) > 0) execute function a369e_s.tr(); create table a369e_s.pk(i int primary key); create table a369e_s.fk(i int references a369e_s.pk on update cascade check (a369e_s.f(i) > 0)); create table a369e_s.fkd(i int default a369e_s.d() references a369e_s.pk on delete set default); create view a369e_s.v as select * from a369e_s.chk; create view a369e_s.vi with (security_invoker) as select * from a369e_s.chk; create function a369e_s.def_ins(int) returns void language sql security definer as 'insert into a369e_s.chk values ($1)'; create table a369e_s.uq(i int primary key check (a369e_s.f(i) > 0), z int); create table a369e_s.nn(i int not null, c int); insert into a369e_s.nn values (1, 1); alter table a369e_s.nn add constraint nn_c_check check (a369e_s.f(c) > 0) not valid;
insert into a369e_s.pk values (1), (2); grant all on all tables in schema a369e_s to a369e_wr, a369e_cr; insert into a369e_s.chk values (1, 1); insert into a369e_s.uq values (1, 1);  insert into a369e_s.dom values (1, 1); insert into a369e_s.trg values (1, 1); insert into a369e_s.pred values (1, 1); insert into a369e_s.part values (1, 1); insert into a369e_s.ix values (1, 1); insert into a369e_s.fk values (1); insert into a369e_s.fkd values (2);
revoke execute on all functions in schema a369e_s from public; grant execute on function a369e_s.def_ins(int) to a369e_wr; reset role; set role a369e_wr;
-- A no row
insert into a369e_s.chk select 1, 1 where false; insert into a369e_s.def(i) select 1 where false; insert into a369e_s.ix select 1, 1 where false; insert into a369e_s.pred select 1, 1 where false; insert into a369e_s.part select 1, 1 where false; insert into a369e_s.dom select 1, 1 where false; insert into a369e_s.trg select 1, 1 where false; insert into a369e_s.def(i, d) values (1, 2); insert into a369e_s.def values (1, 2);
-- B one row
insert into a369e_s.chk values (1, 1); insert into a369e_s.def(i) values (1); insert into a369e_s.def values (1, default); insert into a369e_s.ix values (1, 1); insert into a369e_s.pred values (1, 1); insert into a369e_s.part values (1, 1); insert into a369e_s.part1 values (1, 1); insert into a369e_s.dom values (1, 1); insert into a369e_s.dom values (null, 1); insert into a369e_s.trg values (1, 1); insert into a369e_s.chk values (-1, 1);
-- C update of the column, of another, of no row
update a369e_s.chk set i = 2; update a369e_s.chk set z = 2; update a369e_s.chk set i = 2 where false; update a369e_s.chk set z = 2 where false; update a369e_s.ix set i = 2; update a369e_s.ix set z = 2; update a369e_s.ix set i = 2 where false; update a369e_s.pred set i = 2; update a369e_s.pred set z = 2; update a369e_s.part set i = 2; update a369e_s.part set z = 2; update a369e_s.dom set i = 2; update a369e_s.dom set z = 2; update a369e_s.trg set z = 2; update a369e_s.trg set z = 2 where false; update a369e_s.def set d = default; update a369e_s.def set d = default where false;
-- D delete, select
delete from a369e_s.chk where false; delete from a369e_s.ix where false; delete from a369e_s.pred where false; delete from a369e_s.trg where false; select * from a369e_s.chk; select 1::a369e_s.dm; select null::a369e_s.dm;
-- E view, security_invoker, definer
insert into a369e_s.v values (1, 1); insert into a369e_s.vi values (1, 1); update a369e_s.v set i = 3; select a369e_s.def_ins(3);
-- F foreign keys: cascade, set default by the referenced table's writer
update a369e_s.pk set i = 5 where i = 1; delete from a369e_s.pk where i = 2;
-- G copy
copy a369e_s.def(i) from stdin;
\.
copy a369e_s.def(i) from stdin;
1
\.
copy a369e_s.chk from stdin;
\.
copy a369e_s.chk from stdin;
1	1
\.
copy a369e_s.ix from stdin;
\.
copy a369e_s.part from stdin;
\.
copy a369e_s.dom from stdin;
\.
-- H merge, on conflict
merge into a369e_s.chk using (values (1)) v(a) on i = a when matched then update set i = 2; merge into a369e_s.chk using (values (1)) v(a) on i = a when matched then delete; merge into a369e_s.chk using (values (9)) v(a) on i = a when matched then update set i = 2; merge into a369e_s.chk using (values (9)) v(a) on i = a when not matched then insert values (9, 9); merge into a369e_s.chk using (values (9)) v(a) on i = a when not matched then do nothing; insert into a369e_s.uq values (1, 1) on conflict do nothing; insert into a369e_s.uq values (1, 1) on conflict (i) do update set z = 2;
-- I explain, prepare
explain (costs off) insert into a369e_s.chk values (1, 1); explain (costs off) insert into a369e_s.ix values (1, 1); prepare a(int) as insert into a369e_s.chk values ($1, 1); execute a(1); prepare b(int) as insert into a369e_s.def(i) values ($1); execute b(1); explain (costs off) update a369e_s.chk set i = 1; explain (costs off) insert into a369e_s.def(i) values (1);
-- J owner's right taken away: their own writes, DDL
reset role; set role a369e_ow; revoke execute on function a369e_s.f(int) from a369e_ow; insert into a369e_s.chk values (1, 1); create index on a369e_s.chk (a369e_s.f(i)); alter table a369e_s.chk add check (a369e_s.f(z) > 0); alter table a369e_s.nn validate constraint nn_c_check; reindex table a369e_s.ix; alter table a369e_s.ix alter z type bigint; vacuum full a369e_s.ix; analyze a369e_s.ix; cluster a369e_s.ix using ix_f_idx; alter table a369e_s.chk alter z type bigint; reset role;
-- K superuser DDL over it
reindex table a369e_s.ix; create index on a369e_s.ix (a369e_s.f(z::int)); alter table a369e_s.chk alter z type numeric; vacuum full a369e_s.ix; analyze a369e_s.ix; insert into a369e_s.chk values (1, 1);
-- L execute granted while prepared, revoked after
grant execute on all functions in schema a369e_s to a369e_wr; set role a369e_wr; execute a(1); execute a(2); reset role; revoke execute on all functions in schema a369e_s from a369e_wr; set role a369e_wr; execute a(3); reset role;
drop schema a369e_s cascade; drop owned by a369e_ow, a369e_wr, a369e_cr; drop role a369e_ow, a369e_wr, a369e_cr;
