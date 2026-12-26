-- Every window's frame offsets are evaluated once, before any row is read, the last window's first (calculate_frame_offsets).
create table f46(i int, g int, s text);
insert into f46 select k, k % 3, 'k' || k % 2 from generate_series(1, 12) k;
create function say46(what text, v int) returns int language plpgsql volatile as $$ begin raise notice '% %', what, v; return v; end $$;
select sum(i) over (rows between say46('first', -1) preceding and current row), sum(i) over (order by g rows say46('second', -1) preceding) from f46;
select sum(i) over (order by g rows say46('second', -1) preceding), sum(i) over (rows between say46('first', -1) preceding and current row) from f46;
select sum(i) over (order by i rows -1 preceding), sum(i) over (partition by g order by i rows between null::int preceding and current row) from f46;
select sum(i) over (partition by g order by i rows -1 preceding), sum(i) over (order by i rows between null::int preceding and current row) from f46;
select sum(10 / (i - 1)) over (order by i rows say46('bad', -1) preceding) from f46;
select sum(i) over (rows say46('no rows', -1) preceding) from f46 where false;
select sum(i) over (rows -1 preceding) from f46 where false;
select sum(i) over (rows say46('not asked', -1) preceding) from f46 limit 0;
select row_number() over (order by i rows say46('ignored', -1) preceding) from f46 limit 2;
select i, sum(i) over w, count(*) over w, sum(i) over (partition by g order by i rows say46('other', 2) preceding)
  from f46 window w as (order by i rows between say46('start', 1) preceding and say46('end', 1) following) order by i limit 3;
select x, (select string_agg(c::text, ',') from (select sum(i) over (order by i rows x preceding) c from f46 where i < 5) q) from generate_series(0, 2) x;
-- Partitions under a nondeterministic collation: each window keeps its own frame.
create collation c46 (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
select i, sum(i) over (partition by s collate c46 order by i rows say46('a', 1) preceding), sum(i) over (partition by s collate c46 order by i desc rows say46('b', 2) preceding) from f46 order by i;
-- A frame whose end is before its start is empty.
select i, max(i) over (order by i groups between 0 preceding and 3 preceding), count(*) over (order by i rows between 5 following and 2 following) from f46 where i < 5;
-- An aggregate goes on while its frame's head stays: its argument runs once a row, not once a row of every frame.
create sequence n46;
create function next46(v int) returns int language sql volatile as $$ select nextval('n46')::int * 0 + v $$;
select i, sum(next46(i)) over (order by g range between current row and unbounded following) from f46 order by g, i;
select last_value from n46; alter sequence n46 restart;
select i, array_agg(next46(i)) over (order by g groups between 1 preceding and current row) from f46 order by g, i;
select last_value from n46; alter sequence n46 restart;
select i, sum(next46(i)) over (order by i rows between 20 preceding and 1 following) from f46;
select last_value from n46; alter sequence n46 restart;
select i, sum(next46(i)) over (order by i rows between 2 preceding and current row exclude current row) from f46;
select last_value from n46; alter sequence n46 restart;
-- And past work_mem.
set work_mem = '64kB';
select count(*), sum(s), min(s), max(s) from (select sum(next46(k)) over (order by k / 500 range between current row and unbounded following) s from generate_series(1, 5000) k) q;
select last_value from n46; alter sequence n46 restart;
select count(m), sum(c) from (select max(k) over w m, count(*) over w c from generate_series(1, 5000) k window w as (order by k groups between 0 preceding and 3 preceding)) q;
reset work_mem;
drop table f46;
drop function say46, next46;
drop sequence n46;
drop collation c46;
