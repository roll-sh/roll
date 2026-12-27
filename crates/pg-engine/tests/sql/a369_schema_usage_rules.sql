-- What a user writes into a statement on a view or a table with rules keeps asking for USAGE, however the rules mix it with what was bound before.
create role a369v_sm; create schema hid; create schema pub; grant usage, create on schema pub to a369v_sm; create function hid.f(int) returns int language plpgsql as 'begin raise notice ''hid.f runs''; return $1 + 100; end'; create type hid.en as enum ('a','b'); create function hid.b(int) returns bool language sql as 'select true'; create sequence hid.sq; grant usage on sequence hid.sq to a369v_sm; create function hid.srf() returns setof int language sql as 'select 1'; create table hid.t(x int); insert into hid.t values (5); grant select on hid.t to a369v_sm;
create table pub.t(id int primary key, n int, x text); insert into pub.t values (1, 1, 'a'), (2, 2, 'b'); create table pub.log(a int, b text); grant all on pub.t, pub.log to a369v_sm;
create view pub.v as select id, n, x from pub.t where id > 0; create view pub.v2 as select id, n from pub.v where n < 50 with check option; create view pub.r as select id, n, x from pub.t; create rule ri as on insert to pub.r do instead insert into pub.log values (new.n, new.x) returning a, b::int, b; create rule ru as on update to pub.r do instead (update pub.log set a = new.n where a = old.n; insert into pub.log select new.n, new.x); create rule rd as on delete to pub.r do instead insert into pub.log values (old.id, 'gone'); create rule ra as on insert to pub.t do also insert into pub.log values (new.n * 2, 'also'); create rule rw as on update to pub.t where new.n > 1000 do instead nothing; grant all on pub.v, pub.v2, pub.r to a369v_sm;
create table pub.p(id int, n int) partition by range (id); create table pub.p1 partition of pub.p default; grant all on pub.p to a369v_sm; alter table pub.t enable row level security; create policy po on pub.t using (hid.b(id)) with check (hid.b(n)); create function pub.id(int) returns int language sql as 'select $1'; create function pub.idt(anyelement) returns text language sql begin atomic select $1::text; end; create view pub.fv as select pub.id(n) as k, id from pub.t; grant all on pub.fv to a369v_sm;
create table pub.q(id int primary key, n int); insert into pub.q values (1, 1), (2, 2); create view pub.qv as select id, n from pub.q where id > 0; grant all on pub.q, pub.qv to a369v_sm;
-- each of these names hid itself
set role a369v_sm;
insert into pub.r values (7, hid.f(1), 'x');
insert into pub.r select 7, hid.f(1), 'x';
insert into pub.r(id, n, x) select 8, s, 'x' from hid.srf() s;
insert into pub.r values (7, 1, 'a'::hid.en::text);
insert into pub.r values (7, 1, 'x') returning hid.f(n);
insert into pub.r values (7, (select x from hid.t), 'x');
insert into pub.r values (nextval('hid.sq'), 1, 'x');
update pub.r set n = hid.f(1);
update pub.r set n = 3 where hid.b(id);
update pub.r set n = (select max(x) from hid.t);
update pub.r set (n, x) = (select hid.f(1), 'x');
update pub.r set n = 3 from hid.srf() s where s = id;
delete from pub.r where hid.b(id);
delete from pub.r where id operator(hid.=) 1;
insert into pub.t values (9, hid.f(1), 'x');
insert into pub.q values (1, 1) on conflict (id) do update set n = hid.f(1);
insert into pub.qv values (1, 1) on conflict (id) do update set n = 1 where hid.b(1);
update pub.t set n = hid.f(1);
insert into pub.v values (9, hid.f(1), 'x');
update pub.v set n = hid.f(n) where id = 1;
update pub.v set n = 1 where hid.b(id) returning id;
update pub.v set n = 1 returning hid.f(n);
delete from pub.v where hid.b(id);
update pub.v2 set n = hid.f(n);
delete from pub.v2 where hid.b(id);
insert into pub.v2 values (10, hid.f(1));
merge into pub.qv using (values (1)) s(i) on id = i when matched and hid.b(i) then update set n = 2;
merge into pub.qv using (values (1)) s(i) on id = i when matched then update set n = hid.f(2);
merge into pub.qv using hid.srf() s(i) on id = i when matched then update set n = 2;
insert into pub.p values (1, hid.f(1));
select pub.id(hid.f(1));
select pub.idt('a'::hid.en);
select * from pub.fv where hid.b(k);
select * from pub.v where n = (select x from hid.t);
select * from pub.v order by hid.f(n);
select v.id from pub.v join hid.srf() s on s = v.id;
with c as (insert into pub.r values (7, hid.f(1), 'x') returning a) select * from c;
explain insert into pub.r values (7, hid.f(1), 'x');
prepare q1 as insert into pub.r values (7, hid.f(1), 'x');
create view pub.mine as select hid.f(n) from pub.v;
create table pub.c as select hid.f(1) as n;
create rule mr as on insert to pub.p do also select hid.f(1);
-- and these don't
insert into pub.r values (7, 1, 'x') returning a; update pub.r set n = 4 where id = 1; delete from pub.r where id = 1; insert into pub.t values (9, 5, 'x'); update pub.v set n = 6 where id = 1 returning id; update pub.v2 set n = 7; delete from pub.v2 where id = 9; select * from pub.v order by id; select * from pub.fv order by id; merge into pub.qv using (values (1)) s(i) on id = i when matched then update set n = 2; reset role; select a, b from pub.log order by 1, 2;
set role a369v_sm; merge into pub.qv using (values (1)) s(i) on id = i when matched then update set n = 3; insert into pub.qv values (1, 1) on conflict (id) do update set n = 4 returning id, n; reset role;
-- a view's own default, asked for by DEFAULT and by leaving the column out
create function hid.d(int) returns int language sql as 'select $1 + 40'; create table pub.dt(id int, a int); insert into pub.dt values (1, 1); create view pub.dv as select * from pub.dt; alter view pub.dv alter column a set default hid.d(2); grant all on pub.dv to a369v_sm; set role a369v_sm;
update pub.dv set a = default; select * from pub.dv; insert into pub.dv(id) values (2); insert into pub.dv values (3, default); update pub.dv set (a, id) = (default, 9) where id = 1; merge into pub.dv using (values (2)) s(i) on id = i when matched then update set a = default; merge into pub.dv using (values (7)) s(i) on id = i when not matched then insert values (7, default); update pub.dv set a = hid.d(1); update pub.dv set (a, id) = (default, hid.d(1)); select * from pub.dv order by 1;
reset role;
-- a materialized view refreshed after its owner lost USAGE: by the owner, by a holder of MAINTAIN, by a superuser
create function hid.eq(int, int) returns bool language sql immutable as 'select $1 = $2'; create operator hid.=== (leftarg = int, rightarg = int, function = hid.eq); create collation hid.cl from "C"; grant usage on schema hid to a369v_sm; set role a369v_sm; create materialized view pub.m1 as select hid.d(id) as d, 'a'::hid.en as e, 'hid.t'::regclass is not null as r, (select count(*) from hid.t) as n from pub.dv; create materialized view pub.m2 as select * from pub.m1 where hid.d(1) = 41; create materialized view pub.m3 as select 1 operator(hid.===) 1 as o, x from hid.t; create materialized view pub.m4 as select 'a' collate hid.cl as c, null::hid.t as r, 'hid.sq'::regclass::text as s; reset role; revoke usage on schema hid from a369v_sm; create unique index on pub.m1 (d); create role a369v_mt; grant usage on schema pub to a369v_mt; grant maintain, select on pub.m1, pub.m2, pub.m3, pub.m4 to a369v_mt;
insert into hid.t values (6); set role a369v_sm; refresh materialized view pub.m1; refresh materialized view concurrently pub.m1; refresh materialized view pub.m2; refresh materialized view pub.m3; refresh materialized view pub.m4; select n from pub.m2 limit 1; select * from pub.m3; set role a369v_mt; refresh materialized view pub.m1; refresh materialized view pub.m2; refresh materialized view pub.m3; refresh materialized view pub.m4; reset role; refresh materialized view pub.m1; refresh materialized view pub.m2; refresh materialized view pub.m3; refresh materialized view pub.m4; revoke select on hid.t from a369v_sm; refresh materialized view pub.m1;
-- a condition decides between the statement and what is done instead: of INSERT, DELETE and UPDATE
create function hid.big(int) returns bool language sql immutable as 'select $1 > 5'; create table hid.k(a int); insert into hid.k values (7); create table pub.ct(id int, n int); create table pub.cg(id int, n int); insert into pub.ct values (1, 1), (9, 9); create rule ri as on insert to pub.ct where hid.big(new.id) do instead insert into pub.cg values (new.id, 0); create rule rd as on delete to pub.ct where hid.big(old.id) do instead insert into pub.cg values (old.id, 1); create rule ru as on update to pub.ct where hid.big(old.id) and new.n in (select a from hid.k) do instead insert into pub.cg values (old.id, 2); grant all on pub.ct, pub.cg to a369v_sm; set role a369v_sm;
insert into pub.ct values (2, 2), (8, 8); insert into pub.ct select 3, 3; delete from pub.ct where id in (1, 9); update pub.ct set n = 7; select * from pub.ct order by 1; select * from pub.cg order by 1, 2; insert into pub.ct select 4, 4 where hid.big(1); delete from pub.ct where hid.big(id); update pub.ct set n = 1 where hid.big(id); reset role;
-- USAGE through roles: given and taken along a chain, and by the database's owner
create role a369v_g1; create role a369v_g2 noinherit; create role a369v_g3; grant a369v_g1 to a369v_g3; grant a369v_g3 to a369v_sm; grant a369v_g2 to a369v_mt; grant usage on schema hid to a369v_g1;
set role a369v_sm; select hid.d(1); select hid.d(1); reset role; revoke a369v_g1 from a369v_g3; set role a369v_sm; select hid.d(1); reset role; begin; grant a369v_g1 to a369v_sm; set local role a369v_sm; select hid.d(1); select hid.d(1); rollback; set role a369v_sm; select hid.d(1); reset role; grant a369v_g1 to a369v_g3; set role a369v_sm; select hid.d(1); reset role; revoke usage on schema hid from a369v_g1; set role a369v_sm; select hid.d(1); reset role; grant usage on schema hid to a369v_g1; set role a369v_sm; select hid.d(1); reset role; alter schema hid rename to hid2; create schema hid; set role a369v_sm; select hid.d(1); select hid2.d(1); reset role; drop schema hid; alter schema hid2 rename to hid;
set role a369v_mt; select hid.d(1); reset role; grant pg_read_all_data to a369v_mt; set role a369v_mt; select hid.d(1); reset role; revoke pg_read_all_data from a369v_mt; set role a369v_mt; select hid.d(1); reset role; grant usage on schema hid to pg_database_owner; grant pg_use_reserved_connections to a369v_mt; set role a369v_mt; select hid.d(1);
reset role; drop schema pub, hid cascade; drop role a369v_sm; drop role a369v_mt; drop role a369v_g1; drop role a369v_g2; drop role a369v_g3;
