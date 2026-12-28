-- A user's aggregate or window function is shown with its schema wherever the bare name would find another, or none.
create schema wn; create aggregate wn.sum(int) (sfunc = int4mul, stype = int, initcond = '1'); create aggregate wn.ag(int) (sfunc = int4pl, stype = int, initcond = '100'); create table wt(id int); insert into wt values (2),(3);
create function wn.rn() returns bigint language internal window as 'window_row_number';
create view a1 as select wn.sum(id) s, wn.ag(id) a from wt; select pg_get_viewdef('a1'::regclass);
create view a2 as select wn.sum(id) over () s, wn.ag(id) over () a, wn.rn() over () from wt; select pg_get_viewdef('a2'::regclass);
create view a3 as select id from wt group by id having wn.ag(id) > 1 order by wn.sum(id); select pg_get_viewdef('a3'::regclass); set search_path = wn, public; select pg_get_viewdef('a1'::regclass), pg_get_viewdef('a2'::regclass);
create function public.fa() returns int begin atomic select wn.ag(id) from wt; end; set search_path = public; select pg_get_functiondef('fa'::regproc);
select * from a2;
drop function fa(); drop view a1, a2, a3; drop table wt; drop schema wn cascade;
