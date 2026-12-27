-- EXECUTE on what defaults, domains, partition keys and exclusion constraints call: in COPY, in MERGE's actions, in UPDATE's rows that move and those that stay.
create role a369f_ow; create role a369f_wr; create schema a369f_s authorization a369f_ow; grant usage on schema a369f_s to a369f_wr; set role a369f_ow; create function a369f_s.f(int) returns int language plpgsql immutable as 'begin return $1; end'; create function a369f_s.d() returns int language sql stable as 'select 1'; create domain a369f_s.dm as int check (a369f_s.f(value) > 0); create domain a369f_s.dd as int default a369f_s.d(); create table a369f_s.dom(i a369f_s.dm, z int); create table a369f_s.do2(i int, z a369f_s.dm); create table a369f_s.dod(i int, z a369f_s.dd); create table a369f_s.ex(i int, exclude using btree (a369f_s.f(i) with =)); create table a369f_s.dg(i int, z a369f_s.dm default 3); create table a369f_s.nd(i int, z a369f_s.dm[]); create type a369f_s.co as (a a369f_s.dm); create table a369f_s.cc(i int, z a369f_s.co); create table a369f_s.gd(i int, z a369f_s.dm generated always as (i) stored); create table a369f_s.mu(i int check (a369f_s.f(i) > 0), z a369f_s.dm, d int default a369f_s.d()); create view a369f_s.vv as select * from a369f_s.do2 with check option; create table a369f_s.rt(i int, z int) partition by range (a369f_s.f(i)); create table a369f_s.rt1 partition of a369f_s.rt for values from (0) to (10); create table a369f_s.rt2 partition of a369f_s.rt for values from (10) to (20); insert into a369f_s.rt values (1, 1); insert into a369f_s.dom values (1, 1); insert into a369f_s.do2 values (1, 1); grant all on all tables in schema a369f_s to a369f_wr; revoke execute on all functions in schema a369f_s from public; reset role; set role a369f_wr;
-- A
copy a369f_s.dom from stdin;
1	1
\.
copy a369f_s.dom(z) from stdin;
1
\.
copy a369f_s.do2(i) from stdin;
1
\.
copy a369f_s.dod(i) from stdin;
\.
copy a369f_s.dg(i) from stdin;
\.
copy a369f_s.dg(i) from stdin;
1
\.
-- B
insert into a369f_s.do2(i) values (1); insert into a369f_s.do2(i) select 1 where false; insert into a369f_s.dod(i) values (1); insert into a369f_s.dod(i) select 1 where false; insert into a369f_s.dg(i) values (1); insert into a369f_s.nd(i) values (1); insert into a369f_s.nd values (1, '{1}'); insert into a369f_s.nd values (1, array[1]); insert into a369f_s.cc(i) values (1); insert into a369f_s.cc values (1, row(1)); insert into a369f_s.gd values (1); insert into a369f_s.ex values (1); insert into a369f_s.ex select 1 where false; insert into a369f_s.vv(i) values (1); prepare p(int) as insert into a369f_s.do2(i) values ($1); execute p(1);
-- C
update a369f_s.rt set i = 2; update a369f_s.rt set i = 12; update a369f_s.rt set z = 1; update a369f_s.rt1 set z = 1; update a369f_s.rt1 set i = 3; delete from a369f_s.rt; select * from a369f_s.rt where a369f_s.f(i) = 1; insert into a369f_s.mu(i) select 1 where false; merge into a369f_s.mu using (values (1)) v(a) on i = a when not matched then insert (i) values (1); merge into a369f_s.mu using (values (1)) v(a) on i = a when not matched and a > 5 then insert (i) values (1); merge into a369f_s.mu using (values (1)) v(a) on i = a when not matched and a > 5 then insert (i, z, d) values (1, 1, 1); merge into a369f_s.do2 using (values (9)) v(a) on i = a when matched then update set z = 5 when not matched then do nothing; merge into a369f_s.dod using (values (9)) v(a) on i = a when matched then update set z = default; explain (costs off) insert into a369f_s.do2(i) values (1); explain (costs off) insert into a369f_s.dg(i) values (1);
-- D
reset role; grant execute on function a369f_s.d() to a369f_wr; set role a369f_wr; insert into a369f_s.dod(i) values (1); insert into a369f_s.mu(i, z) values (1, 1);
reset role; drop schema a369f_s cascade; drop role a369f_ow, a369f_wr;
