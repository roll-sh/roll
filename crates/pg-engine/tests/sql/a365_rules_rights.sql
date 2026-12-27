-- The rights a write through views to a relation with rules needs: each view's owner's on what is under it, by column; its policies; what its and the statement's sub-selects name.
create schema a365rr_a; grant usage on schema a365rr_a to public; set search_path = a365rr_a;
create role a365rr_own1; create role a365rr_own2; create role a365rr_own3; create role a365rr_usr; create role a365rr_sec;
create table bt(id int primary key, a int, s text); insert into bt select g, g, 'secret'||g from generate_series(1,5) g; alter table bt owner to a365rr_own1;
create table lg(a int, who text); alter table lg owner to a365rr_own1; 
create view v1 as select id, a, s from bt; alter view v1 owner to a365rr_own1;
create rule ri as on insert to v1 do instead insert into lg values (new.a, current_user||'/ins');
create rule rd as on delete to v1 do instead insert into lg values (old.a, current_user||'/del');
create rule ru as on update to v1 where new.a < 0 do instead nothing; create rule ru2 as on update to v1 do instead insert into lg values (new.a, old.s);
create view v2 as select a, id, s from v1; alter view v2 owner to a365rr_own2; create view v3 as select id, a as aa, s from v2; alter view v3 owner to a365rr_own3;
-- nothing granted between the owners
grant insert, update, delete on v3 to a365rr_usr; grant select (id, aa) on v3 to a365rr_usr;
set role a365rr_usr;
insert into v3(id, aa) values (10, 10); delete from v3 where id = 1; update v3 set aa = 7 where id = 2; update v3 set aa = 7 where s = 'secret2';
reset role; select * from lg order by 1, 2; truncate lg;
-- owners granted
grant select, insert, update, delete on v1 to a365rr_own2; grant select, insert, update, delete on v2 to a365rr_own3;
set role a365rr_usr;
insert into v3(id, aa) values (10, 10); delete from v3 where id = 1; update v3 set aa = 7 where id = 2;
update v3 set aa = 8 where s = 'secret2'; delete from v3 where s = 'secret3'; update v3 set aa = 9 where id = 2 returning s; insert into v3(id, aa) values (1, 1) returning id; insert into v3(id) values (3);
insert into v2(a) values (5); insert into v1(a) values (5); insert into lg values (1); select * from lg; delete from bt;
reset role; select * from lg order by 1, 2; select count(*) from bt; truncate lg;
-- only some columns between
revoke all on v1 from a365rr_own2; grant select (id), delete on v1 to a365rr_own2; grant insert (id) on v1 to a365rr_own2;
set role a365rr_usr; delete from v3 where id = 1; delete from v3 where aa = 1; insert into v3(id) values (4); insert into v3(aa) values (4); update v3 set aa = 1 where id = 1; reset role; select * from lg order by 1, 2; truncate lg;
-- invoker in the middle
grant all on v1 to a365rr_own2; alter view v2 set (security_invoker = true);
set role a365rr_usr; delete from v3 where id = 1; insert into v3(aa) values (4); reset role; grant all on v2 to a365rr_usr; set role a365rr_usr; insert into v2(a) values (6); delete from v2 where id = 2; reset role; select * from lg order by 1, 2; truncate lg;
-- a function of the user in a write does not run as an owner
create function me() returns text language plpgsql as $$ begin return current_user; end $$; alter view v2 set (security_invoker = false); create function tell(int) returns int language plpgsql as $$ begin raise notice 'as %, %', current_user, $1; return $1; end $$;
set role a365rr_usr; insert into v3(id, s) values (1, me()); update v3 set aa = tell(aa) where tell(id) = 2; delete from v3 where tell(id) = 3; reset role; select * from lg order by 1, 2;
reset role; drop schema a365rr_a cascade; drop owned by a365rr_own1, a365rr_own2, a365rr_own3, a365rr_usr, a365rr_sec cascade; drop role a365rr_own1, a365rr_own2, a365rr_own3, a365rr_usr, a365rr_sec;
create schema a365rr_b; grant usage on schema a365rr_b to public; set search_path = a365rr_b;
create role a365rr_o1; create role a365rr_o2; create role a365rr_o3; create role a365rr_u1;
create table bt(id int primary key, a int, s text); insert into bt select g, g*10, 'secret'||g from generate_series(1,6) g; alter table bt owner to a365rr_o1;
create table allowed(id int, a int, owner_only text); insert into allowed values (1,10,'x'),(2,20,'y'),(3,30,'z'); alter table allowed owner to a365rr_o2;
create table other(id int, b int); insert into other values (1,1),(2,2),(5,5); alter table other owner to a365rr_u1;
create table lg(n serial, a int, who text); alter table lg owner to a365rr_o1;
create view v1 as select id, a, s from bt; alter view v1 owner to a365rr_o1;
create rule ri as on insert to v1 do instead insert into lg(a, who) values (new.a, current_user||'/ins/'||coalesce(new.s,'-'));
create rule rd as on delete to v1 do instead insert into lg(a, who) values (old.a, current_user||'/del');
create rule ru as on update to v1 do instead insert into lg(a, who) values (new.a, old.s||'/'||new.id);
create view v2 as select a as aa, id as i, s from v1 where id in (select id from allowed where allowed.a < 100); alter view v2 owner to a365rr_o2;
create view v3 as select i as id, aa as a, s from v2 where exists (select 1 from allowed w where w.id = i and w.a = aa) or i > 5 with check option; alter view v3 owner to a365rr_o3;
grant usage on sequence lg_n_seq to public; grant select, insert, update, delete on v1 to a365rr_o2; grant select, insert, update, delete on v2 to a365rr_o3; grant select on allowed to a365rr_o3;
-- as superuser
delete from v3; delete from v3 where id in (select id from other); delete from v3 where exists (select 1 from other where id = v3.id and a > 10);
update v3 set a = (select b from other where other.id = v3.id) where id < 3;
update v3 x set a = 5 from other o where o.id = x.id; delete from v3 using other where other.id = v3.id;
insert into v3 values (1, 10, 'q'); insert into v3 values (2, 11, 'q'); insert into v2(aa, i) values (1, 1); insert into v3(id, a) select id, b*10 from other where id < 3;
with allowed(id, a) as (select 6, 60) delete from v3 where id in (select id from allowed);
with allowed(id, a) as (select 6, 60) delete from v2;
select a, who from lg order by 1, 2; truncate lg;
-- rights
revoke all on v1 from a365rr_o2; revoke all on v2 from a365rr_o3; revoke all on allowed from a365rr_o3;
grant insert, update, delete on v3 to a365rr_u1; grant select on v3 to a365rr_u1; grant select, insert, update, delete on v1 to a365rr_o2; grant select, insert, update, delete on v2 to a365rr_o3;
set role a365rr_u1; delete from v3; reset role;
grant select(id) on allowed to a365rr_o3; set role a365rr_u1; delete from v3; reset role;
grant select(a) on allowed to a365rr_o3; set role a365rr_u1; delete from v3; update v3 set a = 7 where id in (select id from other); insert into v3 values (1, 10, 'q'); insert into v3 values (3, 11, 'q');
select count(*) from allowed; reset role;
select a, who from lg order by 1, 2; truncate lg;
-- policies of what the views read
alter table allowed enable row level security; create policy p2 on allowed to a365rr_o2 using (true); create policy p3 on allowed to a365rr_o3 using (id = 2); grant select on allowed to a365rr_u1; create policy pu on allowed to a365rr_u1 using (id = 3);
set role a365rr_u1; delete from v3; reset role; select a, who from lg order by 1, 2; truncate lg;
alter table bt enable row level security; alter table bt force row level security; create policy p1 on bt to a365rr_o1 using (id <> 2); set role a365rr_u1; delete from v3; delete from v3 where id < 6; reset role; select a, who from lg order by 1, 2; truncate lg;
-- a table with rules under views, with policies
create table rt(id int, a int, s text); insert into rt select g, g, 's'||g from generate_series(1,5) g; alter table rt owner to a365rr_o1;
create rule rtl as on delete to rt do also insert into lg(a, who) values (old.a, 'gone '||current_user);
create rule rtu as on update to rt where new.a > 100 do instead insert into lg(a, who) values (new.a, 'big');
create rule rti as on insert to rt do also insert into lg(a, who) values (new.a, 'in');
create view w1 as select id, a, s from rt where id < 5; alter view w1 owner to a365rr_o2; create view w2 as select a, id from w1; alter view w2 owner to a365rr_o3;
grant select, insert, update, delete on w1 to a365rr_o3; grant insert, update, delete, select(id) on w2 to a365rr_u1;
set role a365rr_u1; delete from w2 where id = 1; reset role; grant delete on rt to a365rr_o2; set role a365rr_u1; delete from w2 where id = 1; delete from w2; reset role; grant select(id, a) on rt to a365rr_o2; set role a365rr_u1; delete from w2 where id = 1; reset role; grant select on rt to a365rr_o2; set role a365rr_u1; delete from w2 where id = 1; reset role;
select * from rt order by 1; select a, who from lg order by 1, 2; truncate lg;
alter table rt enable row level security; create policy q2 on rt to a365rr_o2 using (id <> 2) with check (id <> 9); create policy q3 on rt to a365rr_u1 using (true); grant update(a), insert(a, id) on rt to a365rr_o2;
set role a365rr_u1; delete from w2; update w2 set a = 200 where id = 4; update w2 set a = 50 where id = 4; update w2 set id = 3; insert into w2 values (5, 5); insert into w2 values (5, 9); insert into w2 values (6, 6) returning id; insert into w2 values (6, 6) returning a; reset role;
select * from rt order by 1; select a, who from lg order by 1, 2; truncate lg;
-- security invoker below
alter view w1 set (security_invoker = true); set role a365rr_u1; delete from w2 where id = 4; reset role; grant select, insert, update, delete on w1, rt to a365rr_u1; set role a365rr_u1; delete from w2 where id = 5; insert into w2 values (3, 3); delete from w2 where id = 3; reset role; select * from rt order by 1; select a, who from lg order by 1, 2; truncate lg;
-- column rights on a relation with rules itself
create view y1 as select id, a, s from bt; alter view y1 owner to a365rr_o1; create rule yu as on update to y1 do instead insert into lg(a, who) values (new.a, 'y'); create rule yi as on insert to y1 do instead insert into lg(a, who) values (new.a, 'yi'); create rule yd as on delete to y1 do instead insert into lg(a, who) values (old.a, 'yd');
grant update(id), insert(id) on y1 to a365rr_u1; set role a365rr_u1; update y1 set id = 3; update y1 set a = 3; update y1 set id = 3 where id = 1; update y1 set id = a; insert into y1(id) values (1); insert into y1(a) values (1); insert into y1 values (1, 2); delete from y1; reset role; grant select(id), delete on y1 to a365rr_u1; set role a365rr_u1; update y1 set id = 3 where id = 1; update y1 set id = a; delete from y1 where id = 1; delete from y1 where a = 1; delete from y1 where y1 is null; reset role; select a, who from lg order by 1, 2; truncate lg;
drop owned by a365rr_o1, a365rr_o2, a365rr_o3, a365rr_u1 cascade; drop role a365rr_o1, a365rr_o2, a365rr_o3, a365rr_u1;
create schema a365rr_c; grant usage on schema a365rr_c to public; set search_path = a365rr_c;
create table t(id int, a int, s text); insert into t select g, g*10, 's'||g from generate_series(1,6) g; create table lg(n serial, a int, s text); create table o(id int, a int, i int); insert into o values (1,1,1),(2,2,2),(6,6,6);
create function see(text) returns bool language plpgsql cost 0.0001 as $$ begin raise notice 'saw %', $1; return true; end $$;
create view r1 as select * from t; create rule rd as on delete to r1 do instead insert into lg(a, s) values (old.a, old.s); create rule ru as on update to r1 do instead insert into lg(a, s) values (new.a, old.s||'>'||new.s); create rule ri as on insert to r1 do instead insert into lg(a, s) values (new.a, new.s);
create view b1 with (security_barrier) as select s, id as i, a from r1 where id > 2; create view b2 as select i as id, a as i, s from b1 where a < 60; create view b3 with (security_barrier) as select * from b2 where i <> 40;
-- a table with rules under barriers
create table u(id int, a int, s text); insert into u select g, g*10, 's'||g from generate_series(1,6) g; create rule ua as on delete to u do also insert into lg(a, s) values (old.a, old.s); create rule uu as on update to u where old.id = 4 do instead nothing;
create view c1 with (security_barrier) as select s, id as i, a from u where id > 2; create view c2 as select i as id, a as i, s from c1 where a < 60; create view c3 with (security_barrier) as select * from c2 where i <> 40;
delete from c3 where see(s) and id = 3; update c3 set s = 'y' where see(s); update c2 set s = 'z' where see(s) returning *; delete from c1 where see(s) returning i, s; select * from u order by 1; select a, s from lg order by 1, 2; truncate lg;
-- names in sub-selects
create view d1 as select a as id, id as a, s from r1; create view d2 as select id as a, a as i, s as id from d1;
delete from d1 where id in (select id * 10 from o); delete from d1 where exists (select 1 from o where o.id = d1.a and a > 10); delete from d1 where exists (select 1 from o where id = d1.a and a = id); delete from d1 where a = (select max(a) from o); delete from d1 where a = (select max(a) from o where o.id < d1.id);
delete from d2 where i in (select i from o where a = 1); delete from d2 x where x.i in (select x.i from o x where x.a = 1); delete from d2 where i = (with d2(i) as (values (3)) select i from d2); update d2 set a = (select a from o where o.i = d2.i), id = (select id::text from o where o.id = d2.i) where i in (select id from o);
delete from d2 using o where d2.i = o.i and o.id = 2; delete from d2 using o d1 where d2.i = d1.i and d1.a = 1; delete from a365rr_c.d2 where a365rr_c.d2.i = 3 and d2.a = 30; update d2 as old set a = old.a + 1 where old.i = 1;
insert into d2(a, i) select a, i from o where i < 3; insert into d2(a, i) select i, a from (select a as i, i as a from o) q; insert into d2 values ((select max(a) from o), 5, 'k');
prepare p(int) as delete from d2 where i = $1 and id = 's'||$1; execute p(3); execute p(4);
do $$ declare i int := 5; a int := 1; id text := 'q'; begin delete from d2 where d2.i = 5; begin delete from d2 where i = 1; exception when others then raise notice '%', sqlerrm; end; end $$;
select a, s from lg order by 1, 2; truncate lg;
-- names the view has for its relation
create view e1 as select q.y as id, q.z, x from r1 as q(x, y, z) where q.y > 10 and x < 6; delete from e1 where id = 30; update e1 set z = 'n' where id = 20 returning 1;
create view e2 as select a365rr_c.r1.id, r1.a from a365rr_c.r1 where a365rr_c.r1.a > 20 and r1.id < 5; delete from e2 where id = 4; create view e3 as select id, a from r1 r where r.a > 20 and r.id < 5; delete from e3 where id = 4;
alter view r1 rename to r0; alter view r0 rename column a to aaa; delete from e1; delete from e2 where a = 30; delete from e3 where e3.a = 30; delete from b3 where id = 3; delete from d2 where a = 20;
select a, s from lg order by 1, 2; truncate lg;
create table w(id int, a int, s text); insert into w select g, g, 'w' from generate_series(1,4) g; create view w1 as select q.y as id, q.x from w as q(x, y) where q.y > 1; create view w2 as select a365rr_c.w.id, a from w where w.id < 4 and a365rr_c.w.a > 0 with check option; delete from w1 where id = 4 returning *; update w1 set id = 5 where x = 3 returning *; insert into w1 values (7, 8) returning *; insert into w2 values (9, 9); insert into w2 values (0, 1) returning *; alter table w rename to ww; alter table ww rename column a to b; update w2 set a = 6 where id = 1 returning *; insert into w1 values (7, 9); update w1 set x = 70 where id = 9 returning *; select * from ww order by 1, 2;
-- ONLY, children
create table pa(id int, a int); create table ch() inherits (pa); insert into pa values (1, 1); insert into ch values (2, 2); create rule pr as on delete to pa do also insert into lg(a, s) values (old.a, 'pa'); create view po as select * from only pa; create view pp as select * from po; create view pq as select * from pa; create view pz as select * from pq; delete from pp; delete from pz; select * from pa; select a, s from lg order by 1, 2; truncate lg;
-- check options with sub-selects
create table ok(id int); insert into ok values (1), (2); create view f1 as select id, a, s from t; create rule f as on insert to f1 do also insert into lg(a, s) values (new.a, new.s); 
create view f2 as select a as id, id as a, s from f1 where a in (select id * 10 from ok) with local check option; create view f3 as select * from f2 where exists (select 1 from ok where id = a) with cascaded check option;
insert into f3 values (10, 1, 'k'); insert into f3 values (10, 5, 'k'); insert into f3 values (50, 1, 'k'); insert into f2 values (20, 9, 'k'); insert into f2 values (21, 2, 'k'); update f3 set id = 20 where id = 10 and s = 'k' returning *; select * from t order by 1, 2, 3; select a, s from lg order by 1, 2;
