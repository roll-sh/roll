-- Values that are equal and not the same (a numeric's scale, 1 month and 30 days, -0): what is
-- kept for one must not answer for the other. Memoize in binary mode compares images
-- (datum_image_eq); the rest is every other place that keeps something by a value.
create collation eq_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create domain eq_dom as numeric;
create type eq_row as (a numeric, b text);
create table eq (id int, n numeric, j jsonb, i interval, f8 float8, f4 float4, na numeric[], d eq_dom, rw eq_row, r numrange, mr nummultirange, c text collate eq_ci, b char(4), tz timetz, big numeric);
insert into eq values
 (1, '1', '{"a": [1]}', '1 mon', '0', '0', '{1}', '1', '(1,x)', '[1,2]', '{[1,2]}', 'ab', 'a', '12:00+00', '1e40'),
 (2, '1.0', '{"a": [1.0]}', '30 days', '-0', '-0', '{1.0}', '1.0', '(1.0,x)', '[1.0,2]', '{[1.0,2]}', 'AB', 'a ', '13:00+01', '10000000000000000000000000000000000000000.00'),
 (3, '1.00', '{"a": [1.00]}', '720:00', '0', '0', '{1.00}', '1.00', '(1.00,x)', '[1,2.0]', '{[1,2.0]}', 'Ab', 'a', '12:00+00', '1e40'),
 (4, null, null, null, null, null, null, null, null, null, null, null, null, null, null),
 (5, '1', '{"a": [1]}', '1 mon', '0', '0', '{1}', '1', '(1,x)', '[1,2]', '{[1,2]}', 'ab', 'a', '12:00+00', '1e40');
analyze eq;
explain (costs off) select id, y from eq, lateral jsonb_path_query(j, '$.a[*]') y;
select id, y from eq, lateral (select n y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select j y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select i y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select f8 y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select f4 y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select na y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select d y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select rw y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select r y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select mr y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select c y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select b y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select tz y, count(*) from generate_series(1, 2) group by 1) x order by id;
select id, y from eq, lateral (select big y, count(*) from generate_series(1, 2) group by 1) x order by id;
-- set-returning functions, and another number of rows for an equal value
select id, y from eq, lateral jsonb_path_query(j, '$.a[*]') y order by id;
select id, y from eq, lateral unnest(na) y order by id;
select id, y from eq, lateral string_to_table('1.0', n::text) y order by id, y;
select id, y from eq, lateral string_to_table(to_oct((-1)::int8), jsonb_pretty(j -> 'a' -> 0)) y order by id, y;
-- the inner side is a table's index scan, whole and partitioned: its own key joins by equality
create table eqk (n numeric, a int, t text);
insert into eqk select g, g, 't' || g from generate_series(1, 3000) g;
create index on eqk (n);
create table eqp (n numeric, t text) partition by range (n);
create table eqp1 partition of eqp for values from (0) to (2);
create table eqp2 partition of eqp for values from (2) to (4000);
insert into eqp select n, t from eqk;
create index on eqp (n);
analyze eqk; analyze eqp;
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (costs off) select eq.id, k.t from eq join eqk k on k.n = eq.n;
select id, s, t from eq left join lateral (select coalesce(scale(eq.n), 9) s, k.t from eqk k where k.n = eq.n) x on x.t <> 'x' order by id;
select id, s, t from eq left join lateral (select eq.n::text || k.t s, k.t from eqp k where k.n = eq.n) x on true order by id;
select id, s from eq join lateral (select eq.n::text || k.t s from eqk k where k.n = eq.n offset 0) x on true order by id;
select eq.id, eq.n, k.n, k.t from eq join eqk k on k.n = eq.n order by eq.id;
reset enable_hashjoin;
reset enable_mergejoin;
-- sub-selects, functions and kept plans
select id, (select max(k.t || eq.n) from eqk k where k.n <= eq.n), (select scale(eq.n) from eqk k where k.n = eq.n) from eq order by id;
create function eq_im(numeric) returns text language plpgsql immutable as $$ begin return $1 || '!'; end $$;
create function eq_st(numeric) returns text language sql stable as $$ select $1 || '!' $$;
select id, eq_im(n), eq_st(n), x, y from eq, lateral eq_im(n) x, lateral eq_st(n) y order by id;
do $$ declare a numeric; o text = ''; begin foreach a in array '{1,1.0,1.00,1}'::numeric[] loop o = o || ' ' || a || ' ' || scale(a) || ' ' || (select a::text) || ' ' || eq_im(a); end loop; raise notice '%', o; end $$;
prepare eq_p(numeric) as select $1::text, scale($1), (select count(*) from eq where n = $1);
execute eq_p(1);
execute eq_p(1.0);
execute eq_p(1.00);
execute eq_p(1);
execute eq_p(1.0);
execute eq_p(1.00);
execute eq_p(1.000);
select id, 1.0, scale(n + 1.0) from eq where id = 1;
select id, 1.00, scale(n + 1.00) from eq where id = 1;
-- which of a group's equal values is shown
select n, count(*) from eq group by n order by n;
select i, count(*) from eq group by i order by i;
select distinct j -> 'a' from eq order by 1;
select id, first_value(n) over (order by n), lag(n) over (partition by n order by id) from eq order by id;
select a.id, b.id, n from eq a join eq b using (n) order by 1, 2;
