-- Stored joins USING columns of relations with column aliases written in their FROM items (cand/a367-62 refused them).
create table a(id int, v int, y int); create table d(id int, x text, k int, y int, v int); create table c(id int, k int); create view dv as select * from d;
insert into a values (1, 2, 3), (5, 5, 5); insert into d values (1, 'x', 9, 3, 2), (2, 'z', 8, 7, 1); insert into c values (1, 4), (6, 6);
-- on the right, the left and both; a list that renames others, a full one, one shorter than the relation; NATURAL
create view w01 as select a.id, t.x from a join d t(id, x) using (id); create view w02 as select t.k, v from a join d t(id, x, k, y, v) using (id, v, y); create view w03 as select t.b from a join d t(id, b) using (id, v);
create view w04 as select id, t.w, c.k from a t(id, w) join c using (id); create view w05 as select id, l.w, r.w as rw from a l(id, w) join c r(id, w) using (id); create view w06 as select id, s.y from a natural join d s(id, x, k, z, w);
create view w07 as select * from a t(id, p, q) natural join c u(id, r); create view w08 as select id, t.c, u.x from a join dv t(id, b, c) using (id) left join d u(id, x) using (id);
-- chains, outer joins, aliases of the joins themselves
create view w09 as select id, a.v, t.x, u.k from a join d t(id, x) using (id) join c u(id, k) using (id) join a z(id, vv) using (id); create view w10 as select * from (a t(id, p) join c u(id, q) using (id)) j; create view w11 as select j.id, j.a1 from (a t(id, p) join d u(id, p) using (id)) j(id, a1);
create view w12 as select id, a.v, t.x from a full join d t(id, x) using (id); create view w13 as select id, a.v, t.x from a right join d t(id, x) using (id); create view w14 as select j.id, a.id as aid, t.x from a join d t(id, x) using (id) as j; create view w15 as select id from a full join d t(id, x) using (id) full join c u(id, q) using (id);
-- a sub-select, a function, VALUES and a CTE with a list, and beside one
create view w16 as select id, q.b from a join (select id, x from d) q(id, b) using (id); create view w17 as select id, a.v from a join generate_series(1, 3) g(id) using (id); create view w18 as select id, r.b from a join (values (1, 'eins'), (2, 'zwei')) r(id, b) using (id);
create view w19 as with e(id, b) as (select id, k from c) select id, e.b, f.z from a join e using (id) join e f(id, z) using (id); create view w20 as select a.id from a where exists (select from d t(id, x) join c u(id, q) using (id) where t.id = a.id); create view w21 as select id from unnest(array[1, 2], array['a', 'b']) with ordinality f(id, l, o) join d t(id, x) using (id);
create materialized view m1 as select a.id from a join d t(id, x) using (id); create table log(id int, x text); create rule r as on insert to a do also insert into log select id, t.x from a z(id, vv) join d t(id, x) using (id) where id = new.id;
create function f() returns bigint language sql begin atomic select count(*) from a join d t(id, x) using (id); end; create policy p on a using (exists (select from a b join d t(id, x) using (id)));
select relname, pg_get_viewdef(oid) from pg_class where relkind in ('v', 'm') and relname ~ '^[wm][0-9]' order by relname;
table w01; table w02; table w03; table w04; table w05; table w06; table w07; table w08; table w09; table w10; table w11; select * from w12 order by 1, 2; select * from w13 order by 1; table w14; select * from w15 order by 1; table w16; table w17; table w18; table w19; table w20; table w21; table m1; insert into a values (2, 7, 7); table log; select f();
-- columns renamed and added below them (a sub-select's, a body's, a rule's and a policy's joins are followed since a367-57)
drop view w20; drop function f(); drop rule r on a; drop policy p on a;
alter table d rename column id to ident; alter table d rename column x to xx; alter table a rename column id to key; alter table a rename column v to p; alter table c rename column k to id2; alter table d add column id int default 7; alter table a add column x int default 8; alter table c add column q int default 9;
select relname, pg_get_viewdef(oid) from pg_class where relkind in ('v', 'm') and relname ~ '^[wm][0-9]' order by relname;
select w01.*, w02.*, w03.* from w01, w02, w03; table w04; table w05; table w06; table w07; table w08; table w09; table w10; table w11; select * from w12 order by 1, 2; select * from w13 order by 1; table w14; select * from w15 order by 1; select * from w16 order by 1; table w19; table w21;
drop table a, c, d, log cascade;
-- a sampled relation's and a WITH query's column aliases show (a dump without them reads other columns)
create table a(id int, v int, y int); insert into a values (1, 2, 3); create view v1 as select * from a as t(y, v, id) tablesample system (100); create view v2 as with w(p, q) as (select id, v from a) select t.q, t.p, u.z from w t(q, p) join w u(q, z) using (q); create view v3 as with w as (select id, v from a) select * from w t(id) natural join w;
select pg_get_viewdef('v1'), pg_get_viewdef('v2'), pg_get_viewdef('v3'); table v1; table v2; table v3; drop table a cascade;
