-- a scan by an index gives its order to the nodes above only as far as the keys are among its columns
create table i (id int primary key, o int, qty int, created date);
insert into i select g, g % 3, (g * 7 + 3) % 4, date '2024-01-01' + g % 8 from generate_series(1, 60) g;
create table k (a int, b int, c int, d int, pad text);
insert into k select g % 3, g % 4, g % 5, (g * 7) % 11, repeat('x', 100) from generate_series(1, 120) g;
create index on k (a, b, c); create index on k (d desc, a);
vacuum analyze i, k; set enable_seqscan = off; set enable_bitmapscan = off;
select created, qty from i order by id;
select qty, created from i order by id desc;
-- the first key dropped, a middle one, the last
select c, b from k order by a, b, c, d limit 12; select c, a from k order by a, b, c, d limit 12; select b, a from k order by a, b, c limit 12; select d from k order by a, b limit 12;
select c, b from (select * from k order by a, b, c, d offset 0) x limit 12; select a, d from k order by d desc, a limit 12; select a from k order by d desc, a limit 12;
-- through two projections
select y, x from (select x, y, z from (select c as x, b as y, a as z from k) p order by z, y, x) q limit 12;
select qty from (select created, qty, id from i order by id) x; select max(qty), count(*) from (select qty, created from i order by id) x;
-- a grouping, distinct, a window, a merge join and a set operation above
set enable_hashagg = off;
select c, count(*) from k group by c order by c; select b, c, count(*) from k group by b, c order by b, c limit 8; select c, b, count(*) from (select c, b from k order by a, b, c) x group by c, b order by c, b limit 8;
select distinct c from k order by c; select distinct c, b from k order by c, b limit 8; select distinct on (b) b, c, d from k order by b, c, d; select distinct qty from i order by qty; select distinct created, qty from i order by created, qty limit 8;
select c, row_number() over (order by c, a, b, d) from k order by 2 limit 8; select qty, rank() over (order by qty) r, count(*) over (partition by created) n from i order by r, n, qty limit 8;
set enable_hashjoin = off; set enable_nestloop = off;
select count(*), sum(x.b * y.qty) from k x join i y on x.c = y.id; select count(*) from (select c, b from k order by a, b, c) x join (select qty, created from i order by id) y on x.c = y.qty;
select x.qty, count(*) from (select qty, created from i order by id) x join k on k.b = x.qty group by x.qty order by x.qty;
set enable_mergejoin = off; set enable_nestloop = on;
select count(*), min(k.d), max(i.qty) from i join k on k.a = i.o and k.b = i.qty; select k.c, i.qty from i join k on k.a = i.o and k.b = i.qty where i.id < 4 order by i.id, k.a, k.b, k.c, k.d;
select qty from i intersect select c from k order by qty; select c from k except all select qty from i order by c limit 8;
