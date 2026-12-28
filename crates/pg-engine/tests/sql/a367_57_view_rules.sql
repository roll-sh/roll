-- A write through updatable views, whatever they call and leave out, is met by the rules of what is under them, at any depth;
-- the views' defaults, conditions and check options hold, and each view's owner's privileges count under it.
create role ow57 login; create role us57 login; create schema z57 authorization ow57; grant usage on schema z57 to us57; set role ow57; set search_path = z57;
create table t(id int, o varchar(20), k int); create table log(a text, u text default current_user);
create rule ri as on insert to t do also insert into log values ('i' || new.id); create rule ru as on update to t where new.o = 'no' do instead nothing; create rule rd as on delete to t where old.id < 3 do instead insert into log values ('d' || old.id);
create view v1 as select o as oo, id as ii, k from t where id < 100; create view v2 as select ii as i2, oo as o2 from v1 where oo <> 'h' and ii > 0; create view v3 as select o2 as o3, i2 as i3 from v2 where i2 <> 50 with check option;
alter view v2 alter o2 set default 'dv2'; alter view v3 alter i3 set default 9; alter view v1 alter oo set default 'dv1'; alter view v1 alter k set default 4;
grant select, insert, update, delete on v3, v2 to us57;
set role us57;
insert into v3(i3) values (1), (2), (3), (4); insert into v3(o3) values ('x'); insert into v3 values ('y', 50); insert into v2 values (50, 'fifty'), (150, 'big'); insert into v3 values ('h', 7); insert into v2 values (7, 'h');
select * from v3 order by i3; update v3 set o3 = 'no' where i3 = 1; update v3 set o3 = o3 || 'z' where i3 in (2, 50, 7); update v3 q set i3 = q.i3 + 10 where q.o3 like 'dv%' and q.i3 = 4 returning q.i3; update v2 set o2 = default where i2 = 50;
delete from v3; delete from v2 where i2 = 7; delete from t; select * from log;
merge into v3 using (values (1)) s(x) on i3 = 99 when not matched then insert (i3) values (70);
reset role; table z57.t; table z57.log;
-- Views that compute, subqueries with columns of the views' names, a view with rules of its own in between, RETURNING.
set role ow57; set search_path = z57; truncate t, log; drop rule ru on t; drop rule rd on t; create table other(i2 int, o2 text, id int); insert into other values (1, 'one', 77), (3, 'three', 78);
create rule ru as on update to t do also insert into log values ('u' || old.id || new.id || coalesce(new.o, '-')); create rule rd as on delete to t do instead delete from t x where x.id = old.id and x.id <> 2 returning x.id, x.o, x.k;
create view c1 as select id as n, upper(o) as big, o as low, k + 1 as next, k from t where k is null or k > 0; create view c2 with (security_barrier) as select big as b, n, low from c1 where n < 50; grant select, insert, update, delete on c1, c2, other to us57; alter view c2 alter low set default 'c2';
create view r1 as select n as rn, low as rl from c1; create rule rr as on insert to r1 do also insert into log values ('r1' || new.rn || new.rl); create rule rq as on update to r1 do instead update c1 set low = new.rl || 'R' where n = new.rn; create view r2 as select rl as x, rn as y from r1; grant select, insert, update, delete on r1, r2 to us57;
set role us57; insert into c2(n) values (1), (2), (3); insert into c2(n, low) select i2 + 10, o2 from other; insert into c1(n, low, k) values (60, 'k', 5) returning *; insert into c2(b, n) values ('x', 4);
select * from c2 order by n; update c2 set low = b || n where n in (select i2 from other) and b = 'C2'; update c2 set low = other.o2 from other where other.i2 = c2.n and other.id > 77; update c1 set low = low || next where next > 5; update c2 set b = 'x';
insert into r2 values ('via', 20), (null, 21); update r2 set x = 'y' where y = 20; select * from r2 order by y; delete from c2 where n > 10 returning *, c2.b; delete from c2 q where n = 2 returning q.n, old.b, new.b; delete from c1 where n = 60 returning big, next;
with w as (select 3 as z) update c2 set low = 'w' from w where n = z; with w as (delete from c2 where n = 3 returning n, b) select * from w; merge into c2 using other on n = i2 when matched then delete;
reset role; create function public.leak57(int) returns bool language plpgsql cost 0.0001 as $$ begin raise notice 'saw %', $1; return true; end $$; set role us57; update c2 set low = 'l' where public.leak57(n);
select * from log order by 1; reset role; revoke select on z57.c2 from us57; set role us57; update c2 set low = 'q' where n = 1; update c2 set low = 'q'; update c2 set low = b;
reset role; revoke all on z57.t from ow57; set role us57; update c2 set low = 'q'; insert into v3(i3) values (8);
reset role; select * from z57.t order by id; reset search_path;
set client_min_messages = warning; drop schema z57 cascade; drop role ow57, us57;
drop function public.leak57(int);
