-- WITH TIES compares by the ORDER BY's keys though nothing above reads them
create table wb(s int, x int); insert into wb select g, 30 from generate_series(1, 40) g; create table wd(a int, k int default 7);
insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd;
select count(*) from (select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q) z;
select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q;
create table wc as select 1 from (select s from wb order by s fetch first 3 rows with ties) q; select count(*) from wc;
insert into wd select 1 from wb order by s fetch first 3 rows with ties; select count(*) from wd; truncate wd;
create sequence ws; alter table wd alter k set default nextval('ws'); insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd;
set enable_seqscan = off; insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd;
create index on wb(x); analyze wb; insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd;
drop index wb_x_idx; create index on wb(s); insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd;
drop index wb_s_idx; create index on wb(x, s); insert into wd (a) select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q; select count(*) from wd; truncate wd; select 1 from (select s from wb where x = 30 order by s fetch first 3 rows with ties) q;
reset enable_seqscan; drop table wb, wd, wc; drop sequence ws;
-- (f(x)).* of a function with OUT parameters in what is stored: SQL functions, views
create function f2(int) returns int language sql as 'select $1'; create function fo(k int, out a int, out b int) language plpgsql as 'begin a := 1; b := 2; end';
select (fo(1)).*;
select f2(2), (fo(1)).*;
create function r1() returns setof record language sql as $$select (fo(1)).*$$; select * from r1() as t(c1 int, c2 int);
create function r2() returns table(x int, y int, z int) language sql as $$select f2(2), (fo(1)).*$$; select * from r2();
create function r3() returns void language sql as $$select f2(2), (fo(1)).*$$; select r3();
create function r4() returns record language sql as $$select 5, (fo(1)).*$$; select * from r4() as t(c0 int, c1 int, c2 int);
create view vv as select f2(2) q, (fo(1)).*; select * from vv;
create function r5() returns setof record language sql begin atomic select 5, (fo(1)).*; end; select * from r5() as t(c0 int, c1 int, c2 int);
create function r6() returns int language sql as $$select 5 from (select (fo(1)).*) z$$; select r6();
select pg_get_viewdef('vv'::regclass); create view vw as select (fo(1)).b, (fo(k => 1)).a from (select 1) z; select * from vw;
drop view vv, vw; drop function r1, r2, r3, r4, r5, r6, fo, f2;
