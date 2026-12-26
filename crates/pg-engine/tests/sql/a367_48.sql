-- PARTITION BY takes the direction and NULLS order of the ORDER BY item it names (transformGroupClause).
create table a367_48(id int primary key, p int, q int, n int, s text);
insert into a367_48 select g, g % 3, g % 2, nullif(g % 4, 0), chr(97 + g % 3) from generate_series(1, 12) g;
analyze a367_48;
select id, p, row_number() over (partition by p order by p desc, id) from a367_48;
select id, n, count(*) over (partition by n order by n desc nulls last, id) from a367_48;
select id, n, count(*) over (partition by n order by n nulls first, id) from a367_48;
select id, s, sum(id) over (partition by s order by s using operator(pg_catalog.>), id) from a367_48;
select id, p, q, rank() over (partition by p, q order by q desc, id, p desc) from a367_48;
select id, p + 1, rank() over (partition by p + 1 order by p + 1 desc, id) from a367_48;
explain (costs off) select id, row_number() over (partition by p order by p desc, id) from a367_48;
explain (costs off) select id, row_number() over (partition by p, n order by n desc nulls last, p desc) from a367_48;
-- A partition list copied from a named window was analysed without the copy's ORDER BY.
select id, p, row_number() over (w order by p desc, id) from a367_48 window w as (partition by p);
select id, p, row_number() over w2 from a367_48 window w as (partition by p), w2 as (w order by p desc, id);
select id, p, row_number() over w from a367_48 window w as (partition by p order by p desc, id);
explain (costs off) select id, row_number() over (w order by p + 1 desc, id) from a367_48 window w as (partition by p + 1);
-- Windows that share a sort, and those that can't.
explain (costs off) select sum(id) over (partition by p order by p desc, id), count(*) over (partition by p order by p desc) from a367_48;
explain (costs off) select sum(id) over (partition by p order by p desc, id), count(*) over (partition by p) from a367_48;
select id, p, sum(id) over (partition by p order by p desc, id), count(*) over (partition by p) from a367_48;
-- The query's ORDER BY: dropped when the window's sort gives it; its keys order several windows.
explain (costs off) select id, rank() over (partition by p order by p desc, id) from a367_48 order by p desc, id;
explain (costs off) select id, rank() over (partition by p order by p desc, id) from a367_48 order by p, id;
select id, p, q, rank() over (partition by p order by id), rank() over (partition by q order by id) from a367_48 order by p;
select id, p, q, rank() over (partition by p order by id), rank() over (partition by q order by id) from a367_48 order by q;
select p, q, count(*), sum(count(*)) over (partition by q order by p), sum(count(*)) over (partition by p order by q) from a367_48 group by p, q;
select p, q, count(*), sum(count(*)) over (partition by q order by p), sum(count(*)) over (partition by p order by q) from a367_48 group by q, p;
select distinct p, q, rank() over (partition by p order by q), rank() over (partition by q order by p) from a367_48 order by p, q;
-- An index gives the descending order.
create index a367_48_ix on a367_48 (p desc, id);
set enable_seqscan = off; set enable_sort = off;
explain (costs off) select id, row_number() over (partition by p order by p desc, id) from a367_48;
select id, p, row_number() over (partition by p order by p desc, id) from a367_48;
reset enable_seqscan; reset enable_sort;
-- Windows never used are analysed too, and see only those before them.
select 1 from a367_48 window w as (order by nope);
select 1 from a367_48 window w as (w2), w2 as (order by id);
select count(*) over w from a367_48 window w as (partition by p), w3 as (w partition by q);
select count(*) over w3 from a367_48 window w as (order by p), w3 as (w order by q);
select count(*) over (w) from a367_48 window w as (order by p rows current row);
create view a367_48_v as select id, row_number() over (partition by p order by p desc, id) r from a367_48;
select pg_get_viewdef('a367_48_v');
select * from a367_48_v order by id limit 3;
drop table a367_48 cascade;
