-- (a, b) = (SELECT ..) in an UPDATE whose rules read NEW: refused when a rule reads one of those columns, and only then.
create table a369w_lg (id int, a int, b int, w text); create table a369w_s (x int, y int); insert into a369w_s values (11, 12);
create table a369w_t (id int primary key, a int, b int, c text); insert into a369w_t values (1, 1, 1, 'x'), (2, 2, 2, 'y'); create view a369w_v as select id as i, b as bb, a as aa, c from a369w_t;
create rule r as on update to a369w_t do also insert into a369w_lg values (old.id, new.a, 0, 'a');
update a369w_t set (a, b) = (select x, y from a369w_s) where id = 1; update a369w_t set (b, c) = (select y, 'q' from a369w_s) where id = 1; update a369w_t set (a, b) = (3, 4) where id = 1; update a369w_t set (a, b) = row(5, 6) where id = 1; update a369w_t set a = (select x from a369w_s) where id = 1; update a369w_v set (aa, bb) = (select x, y from a369w_s) where i = 2; update a369w_v set (bb, c) = (select y, 'z' from a369w_s) where i = 2; update a369w_t set (a) = (select x from a369w_s) where id = 1;
select * from a369w_lg; select * from a369w_t order by id; delete from a369w_lg; drop rule r on a369w_t;
create rule r as on update to a369w_t where new.b > 3 do also insert into a369w_lg values (old.id, old.a, old.b, 'cond');
update a369w_t set (a, b) = (select x, y from a369w_s) where id = 1; update a369w_t set (a, c) = (select x, 'k' from a369w_s) where id = 1; select * from a369w_lg; delete from a369w_lg; drop rule r on a369w_t;
create rule r as on update to a369w_t do also insert into a369w_lg select old.*; create rule r2 as on update to a369w_t do also insert into a369w_lg(id) values (old.b);
update a369w_t set (a, b) = (select 21, 22) where id = 1; select * from a369w_lg; delete from a369w_lg; drop rule r on a369w_t; drop rule r2 on a369w_t;
create rule r as on update to a369w_t do also insert into a369w_lg values (new.*); update a369w_t set (a, b) = (select 31, 32) where id = 1; update a369w_t set (a, b) = (31, 32) where id = 1; select * from a369w_lg; delete from a369w_lg; drop rule r on a369w_t;
create rule r as on update to a369w_t where new.a = 7 do instead nothing; update a369w_t set (a, b) = (select 7, 8); update a369w_t set (b, c) = (select 8, 'n'); drop rule r on a369w_t;
create rule r as on update to a369w_t do instead nothing; update a369w_t set (a, b) = (select 7, 8); drop rule r on a369w_t; prepare q as update a369w_t set (a, b) = (select x, y from a369w_s); execute q; create rule r as on update to a369w_t do also insert into a369w_lg(a) values (new.a); execute q; explain (costs off) update a369w_t set (a, b) = (select x, y from a369w_s); deallocate q;
select * from a369w_t order by id; select * from a369w_lg; drop table a369w_t cascade; drop table a369w_lg, a369w_s;
