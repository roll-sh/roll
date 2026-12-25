-- an enum's index is in the order of its labels' names, jsonb's in its text's: no plan reads them as the type's order
create type m as enum ('low', 'ok', 'high');
create table t (rid int primary key, c m);
insert into t values (19, 'high'), (20, 'low');
create index on t (c);
analyze t;
set enable_seqscan = off; set enable_hashagg = off;
select c from t intersect select coalesce(c) from t;
reset all;
create type st as enum ('todo', 'doing', 'done');
alter type st add value 'blocked' before 'doing'; alter type st add value 'a new one' after 'todo';
create table a (s st, id int, pad text, j jsonb, l st[]);
insert into a select (array['todo', 'doing', 'done', 'blocked', 'a new one'])[1 + i % 5]::st, i, repeat('x', 200), to_jsonb(i % 12),
  array[(array['todo', 'doing', 'done'])[1 + i % 3]]::st[] from generate_series(1, 5000) i;
create index on a (s, id); create index on a (j, id); create index on a (l, id);
create table b as select s, id, j, l from a where id % 7 <> 0;
create table p (s st, id int) partition by range (id);
create table p1 partition of p for values from (0) to (2200); create table p2 partition of p for values from (2200) to (90000);
create index on p (s, id); insert into p select s, id from a;
create table par (s st, id int); create table chi () inherits (par);
insert into par select s, id from a where id % 2 = 0; insert into chi select s, id from a where id % 2 = 1;
create index on par (s, id); create index on chi (s, id);
vacuum analyze a, b, p, par, chi;
-- by default, then with the hashed and sorted forms off
create function setops(rel text, cols text) returns table (op text, n bigint, m bigint) language plpgsql as $$
begin
  foreach op in array array['except', 'except all', 'intersect', 'intersect all', 'union'] loop
    execute format('select count(*) from (select %1$s from %2$s %3$s select %1$s from b) x', cols, rel, op) into n;
    execute format('select count(*) from (select %1$s from b %3$s select %1$s from %2$s) x', cols, rel, op) into m;
    return next;
  end loop;
end $$;
select * from setops('a', 's, id'); select * from setops('a', 'j, id'); select * from setops('a', 'l, id');
select * from setops('p', 's, id'); select * from setops('par', 's, id'); select * from setops('only par', 's, id');
set enable_seqscan = off; set enable_hashagg = off;
select * from setops('a', 's, id'); select * from setops('a', 'j, id'); select * from setops('a', 'l, id');
select * from setops('p', 's, id'); select * from setops('par', 's, id'); select * from setops('only par', 's, id');
select s, id from a order by s, id limit 3; select s, id from p order by s desc, id desc limit 3; select s, id from par order by s, id desc limit 3;
select j, id from a order by j, id limit 3; select j, id from a order by j desc, id limit 3; select distinct j from a order by j;
select s, count(*) from p group by s order by s; select distinct on (s) s, id from par order by s, id;
select s, id, rank() over (order by s) r from a order by r desc, id limit 3; select j, id, rank() over (order by j) r from a order by r desc, id limit 3;
set enable_sort = off;
select s, id from a order by s, id limit 3; select s, id from (select s, id from p union all select s, id from b) x order by s, id limit 4;
reset enable_sort; set enable_hashjoin = off; set enable_nestloop = off;
select count(*) from a join b using (s, id); select count(*) from p full join b using (s, id); select count(*) from a join b using (j, id);
select count(*) from par where not exists (select from b where b.s = par.s and b.id = par.id);
