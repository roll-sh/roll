-- two tables' names swapped under everything that names both: each goes on meaning the table it was made over
create table a (id int, y text); create table b (id int, w text); insert into a values (1, 'a1'), (2, 'a2'); insert into b values (1, 'b1'), (2, 'b2'), (3, 'b3');
create function upd() returns void begin atomic update b set w = b.w || a.y from a where a.id = b.id; end;
create function del() returns void begin atomic delete from b using a where a.id = b.id and a.id = 1; end;
create function mrg() returns void begin atomic merge into b using a on a.id = b.id when matched and a.id = 2 then update set w = a.y when not matched then insert values (a.id, a.y); end;
create function ins() returns void begin atomic insert into b select a.id + 10, a.y from a join b using (id); end;
create view v as select a.y, b.w from a join b using (id); create materialized view m as select b.id, (select max(a.y) from a where a.id = b.id) as y from b;
create table log (t text); create rule r as on insert to a do also update b set w = new.y from a x where x.id = b.id and b.id = new.id;
alter table a rename to tmp; alter table b rename to a; alter table tmp rename to b;
select pg_get_functiondef(oid) from pg_proc where proname in ('upd', 'del', 'mrg', 'ins') order by proname;
select pg_get_viewdef('v'::regclass), pg_get_viewdef('m'::regclass); select definition from pg_rules where rulename = 'r';
select upd(); select * from a order by id; select mrg(); select ins(); select * from a order by id, w; select del(); select * from a order by id, w; select * from v order by y; refresh materialized view m; select * from m order by id;
insert into b values (3, 'new'); select * from a order by id, w;
drop view v; drop materialized view m; drop function upd, del, mrg, ins; drop table a, b, log;
