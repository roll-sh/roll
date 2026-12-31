-- arrays whose columns' collations conflict are ordered as far as no two elements are compared
create collation aoc (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create table aot(z text collate aoc, y text collate "de-x-icu"); insert into aot select v, v from unnest(array['a', 'A', 'b']) v;
select array[z, y] < array[]::text[] from aot; select array[z, y] < array[null, 'b'] from aot; select array[z, y] >= array[z, y, y] from aot limit 1; select array[z, y] > '{}', '{}' < array[z, y], '{}'::text[] <= (array[z, y])[3:4], array[null, z, y] < array[null, 'a'], (array[z, y])[3:4] >= (array[y, z])[3:4] from aot limit 1; select array[z, y] <= array[null, null] from aot limit 1; select array[null, z, y] > array[null]::text[] from aot limit 1;
select greatest(array[z, y], '{}') from aot limit 1; select count(*) from aot where array[z, y] between '{}' and '{}'; select array[z,y] is distinct from '{}' from aot limit 1; 
drop table aot; drop collation aoc;
