-- an ORDER BY of a COLLATE "C" column over a merge join: whatever the join's outer side is, its order counts only under the key's collation
CREATE DATABASE locale_oj LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C' TEMPLATE template0;
\c locale_oj
create table r(c text collate "C", d text, n int); insert into r values ('a', 'a', 1), ('B', 'B', 2), ('b', 'b', 3), ('A', 'A', 4); create table s as select * from r; alter table s alter c type text collate "C"; vacuum analyze r; vacuum analyze s;
create function same(text) returns setof text language sql stable as 'select d from r where $1 is not null'; create function same_c(text) returns setof text language sql stable as 'select c from r where $1 is not null';
set enable_hashjoin = off; set enable_nestloop = off; set enable_hashagg = off;
select x.c from r x full join s y on x.c = y.c left join s j on j.c = x.c order by x.c;
select x.d from r x full join s y on x.d = y.d left join s j on j.d = x.d order by x.d;
select x.d from r x full join s y on x.d = y.d left join s j on j.d = x.d order by x.d collate "C";
select x.c from r x full join s y on x.c = y.c left join s j on j.c = x.c order by x.c collate "en-x-icu" desc;
select x.c from r x full join s y on x.c = y.c left join s j on j.c = x.c order by x.c limit 2;
select distinct on (x.c) x.c, j.n from r x full join s y on x.c = y.c left join s j on j.c = x.c order by x.c, j.n limit 3;
select x.c, count(*) from r x full join s y on x.c = y.c left join s j on j.c = x.c group by x.c;
select x.c, row_number() over (order by x.c) from r x full join s y on x.c = y.c left join s j on j.c = x.c;
select x.c from (select min(c) c from r group by n) x join (select max(c) c from s group by n) y on x.c = y.c order by x.c;
with x as materialized (select c from r) select x.c from x join s y on x.c = y.c order by x.c;
with x as materialized (select c from r) select z.c from (with w as materialized (select c from x) select c from w) z join s y on z.c = y.c order by z.c;
with recursive x as (select c, 1 k from r union all select x.c, k + 1 from x join s y on x.c = y.c where k < 2) select x.c from x join s y on x.c = y.c order by x.c limit 3;
select x.c from (select c || '' c from r offset 0) x join s y on x.c = y.c order by x.c;
select x.c from (select max(c) over (partition by n) c from r) x join s y on x.c = y.c order by x.c;
select x.c from (select c from r union select c from s) x join s y on x.c = y.c order by x.c;
select x.c from (select c from r union all select d from s) x join s y on x.c = y.c order by x.c;
select x.c from (select c, generate_series(1, 1) g from r) x join s y on x.c = y.c order by x.c;
select x.c from (values ('a' collate "C"), ('B')) x(c) join s y on x.c = y.c order by x.c;
select x.c from (values ('a'), ('B')) x(c) join s y on x.c = y.d order by x.c;
select x.c from unnest(array['a', 'B', 'b'] collate "C") x(c) join s y on x.c = y.d order by x.c;
select x.c from unnest(array['a', 'B', 'b']) x(c) join s y on x.c = y.d order by x.c;
select x.c from same_c('x') x(c) join s y on x.c = y.c order by y.c;
select x.c from (select (select c from r where n = y.n) c from s y offset 0) x join s y on x.c = y.c order by x.c;
-- a grouping under a set operation, its key's collation found through a partitioned table, a set-returning select list, a CTE
create table p(e text collate "en-x-icu", n int) partition by range (n); create table p1 partition of p for values from (0) to (3); create table p2 partition of p for values from (3) to (9); insert into p select d, n from r; create table q as select * from p; alter table q alter e type text collate "en-x-icu"; create index on q(e); vacuum analyze p; vacuum analyze q; set enable_seqscan = off;
select array(select k from (select k from (select distinct k, n from (select e k, n from p offset 0) a) l intersect select e from q) z order by k);
select array(select k from (select k from (select k, max(n) from (select e k, n from p) a group by k) l union select e from q) z order by k);
select array(select k from (select k from (select distinct k, n from (select k, n, generate_series(1, 2) from (select e k, n from q) b) a) l intersect select e from q) z order by k);
select array(select k from (with c as materialized (select e k, n from q) select k from (select distinct k, n from c) l intersect select e from q) z order by k);
select array(select k from (with c as materialized (select c k, n from r) select k from (select distinct k, n from c) l intersect select c from r) z order by k);
select array(select k from (select k from (select distinct k, n from (select lower(e) k, n from q offset 0) a) l union select e from q) z order by k);
select array(select k from (select k from (select lower(e) || 'x' k, count(*) from q group by 1) l intersect select e || 'x' from q) z order by k);
select array(select k from (select k from (select distinct k, n from (with c as materialized (select d k, n from r) select * from c) a) l intersect select d from r) z order by k);
select array(select k from (select k from (select distinct k, n from (with c as materialized (select d::char(3) k, n from r) select * from c) a) l except all select d::char(3) from r) z order by k);
select array(select k from (select k from (select k, n from (with recursive c as (select d k, n from r union select k, n from c where n < 0) select * from c) a group by k, n) l intersect select d from r) z order by k);
set enable_hashagg = off; set enable_sort = on;
select distinct d, n from r; select distinct lower(d) || n from r; select d from r group by d; select upper(d) || n from r group by 1; with c as materialized (select d k, n from r) select distinct k, n from c; select d from r union select d from s; select distinct c, n from r; select c from r group by c; select lower(d), count(*) from r group by lower(d) order by lower(d) desc;
-- a merge join sorts under its columns' own collation, and no Sort is needed over it
reset all; set enable_hashjoin = off; set enable_nestloop = off; set enable_material = off;
explain (costs off) select x.c from r x join s y on x.c = y.c order by x.c;
explain (costs off) select x.d from r x join s y on x.d = y.d order by x.d;
select x.d from r x join s y on x.d collate "C" = y.d order by x.d collate "C";
explain (costs off) select x.e from p x join q y on x.e = y.e order by x.e;
explain (costs off) select x.c from r x full join s y on x.c = y.c left join s j on j.c = x.c order by x.c;
create table v(b char(3) collate "C", v varchar(5) collate "C", x text collate "de-x-icu"); insert into v select d, d, d from r; vacuum analyze v;
select x.b, x.v, x.x from v x join v y on x.b = y.b order by x.b; select x.v from v x join v y on x.v = y.v order by x.v; explain (costs off) select x.v from v x join v y on x.v = y.v order by x.v; explain (costs off) select x.b from v x join v y on x.b = y.b order by x.b; explain (costs off) select x.x from v x join v y on x.x = y.x order by x.x;
-- a cast to name has its input's collation, not name's own "C"
reset all; set enable_hashagg = off;
select d::name k from r except select k from (select k, rank() over (order by k) from (select d::name k from r) q) m;
select count(*) from (select k from (select k, row_number() over (order by k) from (select d::name k from r) q) m intersect all select d::name k from r) z;
select distinct k from (select d::name k from r offset 0) l; select d::name k from r group by 1; select k from (select d::name k from r) l order by k; create table nn as select d::name nm from r; vacuum analyze nn;
set enable_hashjoin = off; set enable_nestloop = off;
select l.k from (select d::name k from r) l join (select d::name k from r) m on l.k = m.k; select l.k from (select d::name k from r) l join nn m on l.k = m.nm; select l.k from (select d::name k from r) l join nn m on l.k = m.nm order by l.k; select l.k from (select d::name k from r) l join (select d::name k from r) m on l.k = m.k order by l.k; select l.k from (select d::name k from r) l where l.k = 'a'::name;
\c postgres
DROP DATABASE locale_oj;
