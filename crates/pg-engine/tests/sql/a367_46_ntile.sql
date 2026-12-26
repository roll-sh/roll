-- ntile reads its number of buckets once a partition: at the first row whose argument isn't NULL (window_ntile).
create function say46(v int) returns int language plpgsql volatile as $$ begin raise notice 'buckets %', v; return v; end $$;
select i, ntile(4 - i) over (order by i), ntile(nullif(i, 1)) over (order by i) from generate_series(1, 8) i;
select i, g, ntile(say46(g + 1)) over (partition by g order by i) from (select i, i % 3 g from generate_series(1, 9) i) q;
select i, ntile(say46(i - 1)) over (order by i) from generate_series(1, 4) i;
select i, ntile(null::int) over (order by i) from generate_series(1, 2) i;
set work_mem = '64kB';
select count(*), sum(n), max(n), count(distinct n) from (select ntile(5001 - k) over (order by k) n from generate_series(1, 5000) k) q;
select n, count(*) from (select ntile(nullif(k, 1) + 1) over (order by k) n from generate_series(1, 5000) k) q group by n order by n nulls first;
reset work_mem;
drop function say46;
