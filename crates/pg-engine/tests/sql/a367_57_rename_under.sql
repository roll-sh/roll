-- a rename while something else reads what is renamed: a CHECK of an inheriting table below a view of a view, policies, generated columns,
-- a publication's row filter
create schema a; create schema b; create schema c;
create function a.f(int) returns int language sql as 'select $1 + 1';
create table a.t (id int, v int, constraint ck1 check (a.f(v) > 0)); create table a.chi (extra int) inherits (a.t); create table b.t (id int, v int);
create view a.v as select id from a.t; create view b.v as select id from b.t;
create view c.vv as select x.id from a.v x join b.v y using (id);
create view c.sub as select id from a.t where v = any (select v from b.t where b.t.v > 101) and exists (select from a.v where a.v.id = a.t.id);
insert into a.t values (1, 1), (2, 102); insert into b.t values (1, 2), (2, 102);
alter table a.t rename column v to vv;
select pg_get_viewdef('c.sub'::regclass); select * from c.sub;
alter schema a rename to aa;
select pg_get_viewdef('c.vv'::regclass), pg_get_viewdef('c.sub'::regclass); select * from c.vv order by id; select * from c.sub;
select conrelid::regclass, pg_get_constraintdef(oid) from pg_constraint where conname = 'ck1' order by 1;
-- a generated column and a policy of the table below, for an owner they apply to
create role a367_under; grant all on schema b, c to a367_under; set role a367_under;
create table b.g (id int, w int, twice int generated always as (w * 2) virtual, thrice int generated always as (w * 3) stored); alter table b.g enable row level security; alter table b.g force row level security;
create policy p on b.g using (w < 10) with check (w <> 5); create table b.gc (x int) inherits (b.g); insert into b.g (id, w) values (1, 1), (2, 20);
insert into b.g (id, w) values (1, 1), (2, 4);
create view c.g1 as select id, twice from b.g; create view c.g2 as select g1.id, g1.twice, g.thrice from c.g1 join b.g using (id); create function c.body() returns bigint begin atomic select sum(w) from b.g; insert into b.g (id, w) values (9, 9); select count(*) from c.g2; end;
alter table b.g rename column w to ww; select * from c.g2 order by id; select c.body(); select pg_get_viewdef('c.g2'::regclass);
alter table b.g rename column twice to two; select * from c.g2 order by id; select pg_get_viewdef('c.g1'::regclass);
reset role; select qual, with_check from pg_policies where policyname = 'p' and schemaname = 'b';
-- a publication's filter and columns
create table b.p (id int, v int); create publication a367_under_pub for table b.p (id, v) where (id operator(pg_catalog.>) 5 and v is not null);
alter table b.p rename column id to idd; alter table b.p rename to p2; select tablename, attnames, rowfilter from pg_publication_tables where pubname = 'a367_under_pub';
drop publication a367_under_pub; drop schema aa, b, c cascade; drop role a367_under;
-- the default of a view's column, and a role without rights in a schema that has the old name now
create role a367_under; create schema a; create function a.f(int) returns int immutable language sql as 'select $1 + 1'; create table t (id int, v int, check (a.f(v) > 0));
create view v as select id, v from t; alter view v alter v set default a.f(9); create view w as select id, a.f(v) as fv, a.f(id) from t; grant all on t, v, w to a367_under;
alter schema a rename to aa; select pg_get_expr(adbin, adrelid) from pg_attrdef where adrelid = 'v'::regclass; insert into v (id) values (0) returning *; delete from t; create schema a; grant usage on schema aa to a367_under; alter function aa.f(int) rename to ff;
select pg_get_expr(adbin, adrelid) from pg_attrdef where adrelid = 'v'::regclass; select pg_get_viewdef('w'::regclass);
set role a367_under; insert into v (id) values (1); insert into v values (2, 3); select * from w order by id; reset role;
drop schema a, aa cascade; drop view if exists v, w; drop table t; drop role a367_under;
-- a table that takes the name of a row of ON CONFLICT or RETURNING
create table t (id int primary key, v text); create function b() returns int begin atomic insert into t values (1, 'x') on conflict (id) do update set v = excluded.v || t.v where t.id > 0 returning id; end;
alter table t rename to old; select b(), b(); select * from old; alter table old rename to new; select b(); select pg_get_functiondef('b'::regproc); alter table new rename to excluded; select b(); select pg_get_functiondef('b'::regproc); select * from excluded; drop function b; drop table excluded;
