-- tests/data/old_sessions.tar.gz: made by a build from before names format 2 (36d402362d): what depended on the sessions that wrote and read it.
create role oss_w login; create role oss_o login; grant all on schema public to oss_w, oss_o; create table keep (id int); insert into keep select generate_series(1, 5); grant all on keep to oss_o;
-- another role's aggregate, the only one of its name
set role oss_w; create aggregate mysum(int) (sfunc = int4pl, stype = int, initcond = '0'); create aggregate max(point) (sfunc = point_add, stype = point); reset role;
set role oss_o; create view v1 as select mysum(id) as s, max(id) as m from keep; create view v2 as select id, mysum(id) over (order by id) as s from keep; create view v3 as select max(point(id, id)) as p from keep; create function f1() returns bigint begin atomic select mysum(id) from keep; end; reset role;
-- literals the sessions read, every one of them in New York with days first
set timezone = 'America/New_York'; set datestyle = 'ISO, DMY';
create table t (id int, ts timestamptz, d date); insert into t select g, '2026-05-31 12:00+00'::timestamptz + g * interval '1 hour', '2026-01-28'::date + g from generate_series(0, 47) g;
create index p1 on t (id) where ts > '2026-06-01 00:00'::timestamptz; create index p2 on t (id) where d >= '02/03/2026'::date; create index p3 on t ((ts - '2026-06-01 00:00'::timestamptz)); create index p4 on t (id) where ts > '2026-06-01 00:00+00'::timestamptz;
create table pl (id int, ts timestamptz) partition by list ((ts > '2026-06-01 00:00'::timestamptz)); create table pl1 partition of pl for values in (true); create table pl2 partition of pl for values in (false); insert into pl select id, ts from t where id < 24; analyze;
-- bodies and rules whose NATURAL joins are of a DELETE, an UPDATE, a MERGE
create table a (id int, x int); create table c (id int, x int); create table l (id int); insert into a values (1, 1), (2, 2); insert into c values (1, 0), (2, 0), (3, 0);
create procedure n1() begin atomic delete from c m using a s natural join a s2 where m.id = s.id and s.id = 1; end; create procedure n2() begin atomic update c m set x = s.x from a s natural join a s2 where m.id = s.id; end;
create procedure n3() begin atomic merge into c m using (a s natural join a s2) on m.id = s.id when matched then update set x = s2.x + 1; end; create rule r as on insert to l do also delete from c using a s natural join a s2 where c.id = s.id;
-- a body nobody can tell the meaning of
create text search configuration tc (copy = simple); create function f2() returns bigint begin atomic select to_tsvector('tc', 'x'); delete from keep where id > 2; select 1::bigint; end; alter text search configuration tc rename to tc9;
