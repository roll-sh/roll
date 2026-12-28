-- A body that writes a view goes by the view's columns, in SET and in a conflict target: whatever they, or those of the table under it, are called since.
create table d (id int primary key, w int, x int default 0); create view vd as select id as vid, w as vw, x + 1 as x1 from d; insert into d values (1, 1);
insert into vd (vid, vw) values (1, 5) on conflict (vid) do update set vw = excluded.vw + vd.vw; select * from d;
insert into vd (vid, vw) values (1, 5) on conflict (id) do nothing;
insert into vd (vid, vw) values (1, 6) on conflict (vid) where vw > 0 do nothing;
create view ve as select id, w from d; create function f() returns int begin atomic insert into ve (id, w) values (1, 7) on conflict (id) do update set w = excluded.w * 2 returning w; end; create procedure m() begin atomic merge into ve using (values (1, 3), (9, 9)) s(a, b) on a = ve.id when matched then update set w = b + ve.w when not matched then insert (id, w) values (a, b); update ve set (w, id) = (select 4, ve.id) where ve.w < 0; end;
select f(); alter table d rename column id to nid; alter table d rename column w to nw; select f(); select pg_get_functiondef('f'::regproc);
alter view ve rename column id to vid; alter view ve rename column w to vw; select f(); call m(); select pg_get_functiondef('f'::regproc), pg_get_functiondef('m'::regproc); select * from ve order by 1;
create procedure i() begin atomic insert into ve (vid, vw) values (20, 1); end;
alter view ve rename column vw to w2; call i(); select * from ve order by 1; select pg_get_functiondef('i'::regproc);
drop procedure m(), i(); drop function f(); drop view vd, ve; drop table d;
