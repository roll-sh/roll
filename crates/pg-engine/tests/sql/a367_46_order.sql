-- golden: raw-order
-- Windows whose keys differ by a COLLATE as written are two sorts; one the binder adds isn't.
create table a367_46o as select k i, case when k % 2 = 0 then chr(97 + (k * 5) % 4) else chr(65 + (k * 3) % 4) end c from generate_series(1, 20) k;
select i, c, sum(i) over (order by c collate "und-x-icu", i), sum(i) over (order by c collate "C", i) from a367_46o;
select i, c, sum(i) over (order by c collate "C", i), sum(i) over (order by c collate "und-x-icu", i) from a367_46o;
-- The WINDOW clause's order counts, not the calls'; a key once.
select i, c, rank() over w1, rank() over w2 from a367_46o window w2 as (order by c collate "C" desc, i), w1 as (order by i % 7, i);
explain (costs off) select rank() over w1, rank() over w2 from a367_46o window w2 as (order by c), w1 as (order by i);
explain (costs off) select rank() over (order by i, i desc) from a367_46o;
-- An offset of ROWS or GROUPS is coerced as LIMIT's is, in a window nobody uses too.
select i from a367_46o where i < 3 window w as (order by i rows between 1.5 preceding and current row) order by i;
select i, sum(i) over (order by i rows between 1.5 preceding and current row) from a367_46o where i < 5;
select i, sum(i) over (order by i groups between 0.4::float8 preceding and 1.6::real following) from a367_46o where i < 5;
select i, sum(i) over (order by i rows between null::numeric preceding and current row) from a367_46o where i < 5;
select i, sum(i) over (order by i rows between 'x'::text preceding and current row) from a367_46o where i < 5;
select i from a367_46o window w as (order by i groups between true preceding and current row);
drop table a367_46o;
