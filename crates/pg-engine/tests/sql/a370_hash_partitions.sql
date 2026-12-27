-- hash partitions by types whose equal values aren't written alike: each row is where 18.6 puts it, and found from there
create extension citext; create collation nd (provider = icu, locale = 'und-u-ks-level1', deterministic = false);
create type ndrange as range (subtype = text, collation = nd); create type ct as (a int, b numeric); create type cx as (a text collate nd, b int[]);
create function parts(n int, typ text, vals text[]) returns table (v text, part text, eq text, among text, generic text) language plpgsql as $$
declare i int; r text; c text := case when typ in ('ct', 'cx') then '::' || typ else '' end; begin
  execute format('create table h%s (k %s, n int) partition by hash (k)', n, typ);
  for i in 0 .. 2 loop execute format('create table h%1$s_%2$s partition of h%1$s for values with (modulus 3, remainder %2$s)', n, i); end loop;
  foreach r in array vals loop execute format('insert into h%s values (%L, %s)', n, r, array_position(vals, r)); end loop;
  foreach v in array vals loop
    execute format('select string_agg(distinct right(tableoid::regclass::text, 1), '' ''), string_agg(n::text, '' '' order by n) from h%s where k = %L%s', n, v, c) into part, eq;
    execute format('select string_agg(n::text, '' '' order by n) from h%s where k in (%L%s, null)', n, v, c) into among;
    execute format('select string_agg(h.n::text, '' '' order by h.n) from (select k from h%1$s where n = %2$s) o join h%1$s h on h.k = o.k', n, array_position(vals, v)) into generic;
    return next;
  end loop; end $$;
select * from parts(1, 'char(3) collate nd', '{b,B,"b  ",c,á,abc}');
select * from parts(2, 'bpchar collate nd', '{b,"B ","b  ",c,á}');
select * from parts(3, 'text collate nd', '{b,B,"b ",c}');
select * from parts(4, 'bpchar', '{b,"b  ",B,c}');
select * from parts(5, 'citext', '{a,A,b,c,d}');
select * from parts(6, 'int4range', '{"[1,3)","(0,2]",empty,"[2,9)","(,5)","[7,)","(,)"}');
select * from parts(7, 'numrange', '{"[1,2)","[1.0,2.00)","(1,2]",empty,"[2,9)"}');
select * from parts(8, 'ndrange', '{"[a,b)","[A,B)","[b,c)",empty}');
select * from parts(9, 'nummultirange', '{"{[1,2)}","{[1.0,2.0)}","{}","{[1,2),[3,4)}"}');
select * from parts(10, 'ct', '{"(1,1.0)","(1,1)","(2,1)","(,)","(1,)"}');
select * from parts(11, 'cx', '{"(a,\"{1,2}\")","(A,\"{1,2}\")","(b,{})","(,)"}');
select * from parts(12, 'char(3)[] collate nd', '{"{b}","{\"B  \"}","{c}","{}"}');
select * from parts(13, 'int4range[]', '{"{\"[1,3)\"}","{\"(0,2]\"}","{empty}"}');
-- pruned: only one partition is read, at plan time and when the value is known
explain (costs off) select n from h1 where k = 'B'; set plan_cache_mode = force_generic_plan; prepare q(int4range) as select n from h6 where k = $1; explain (analyze, costs off, timing off, summary off, buffers off) execute q('(0,2]'); reset plan_cache_mode;
update h1 set n = n + 10 where k = 'B' returning n; delete from h2 where k = 'B' returning n; select count(*) from h2;
create table u (k char(3) collate nd primary key, n int) partition by hash (k); create table u0 partition of u for values with (modulus 2, remainder 0); create table u1 partition of u for values with (modulus 2, remainder 1);
insert into u values ('b', 1), ('c', 1); insert into u values ('B', 5) on conflict (k) do update set n = u.n + excluded.n returning *; insert into u values ('B', 5);
create table f (k char(3) collate nd references u); insert into f values ('B'), ('C'); delete from u where k = 'b';
-- types without a hash operator class
create table hm (k money) partition by hash (k); create table hb (k bit(3)) partition by hash (k); create table hv (k tsvector) partition by hash (k); create table hj (k json) partition by hash (k); create table hr (k money) partition by range (k);
-- extensions' types, by their classes' own functions; and in arrays and composites
create extension ltree; create extension hstore; create extension isn; create extension cube; create type cl as (p ltree, h hstore, c citext, d numeric[]);
select * from parts(14, 'ltree', '{a.b,a,"",a.b.c,b,Top.Science}');
select * from parts(15, 'hstore', '{a=>1,"a=>1, b=>2","",b=>NULL}');
select * from parts(16, 'ltree[]', '{"{a.b,c}","{}","{a}"}');
create table h17 (k cl, n int) partition by hash (k); create table h17_0 partition of h17 for values with (modulus 3, remainder 0); create table h17_1 partition of h17 for values with (modulus 3, remainder 1); create table h17_2 partition of h17 for values with (modulus 3, remainder 2);
insert into h17 select row(('a.b' || g)::ltree, hstore('k', g::text), 'X' || g, array[g * 1.10]), g from generate_series(1, 9) g; select tableoid::regclass, string_agg(n::text, ' ' order by n) from h17 group by 1 order by 1; select n from h17 where k = row('a.b7'::ltree, 'k=>7'::hstore, 'x7', '{7.7}')::cl;
-- a part that can't be hashed: refused where 18.6 does
create domain d_range as int4range; create domain d_mr as int4multirange; create domain d_dr as d_range; create domain d_arr as int[]; create domain d_ct as ct; create domain d_char as char(5); create domain d_cit as citext; create domain d_ra as int4range[]; create type mr as range (subtype = money);
do $$ declare t text; w text; r text; v text; begin
 for t, v in values ('d_range', '[1,2)'), ('d_mr', '{[1,2)}'), ('d_dr', '[1,2)'), ('d_arr', '{1,2}'), ('d_ct', '(1,2)'), ('d_char', 'ab'), ('d_cit', 'Ab'), ('d_ra', '{"[1,2)"}'), ('isbn13', '978-0-393-04002-9'), ('upc', '012345678905'), ('xid8', '1'), ('money', '1'), ('mr', '[1,2)'), ('bit(3)', '101'), ('varbit', '101'), ('tsvector', 'a'), ('json', '1'), ('point', '(1,1)'), ('cube', '(1)'), ('ltree', 'a.b'), ('oidvector', '1 2'), ('int2vector', '1 2'), ('timetz', '10:00+01') loop
  foreach w in array array['bare', 'row', 'array', 'row in row'] loop
   begin
    r := 'table'; if w like 'row%' then execute format('create type w1 as (n int, x %s)', t); execute 'create type w2 as (m int, y w1)'; end if;
    execute format('create table h (k %s) partition by hash (k)', case w when 'bare' then t when 'row' then 'w1' when 'array' then t || '[]' else 'w2' end);
    r := 'partition'; for i in 0 .. 2 loop execute format('create table h_%1$s partition of h for values with (modulus 3, remainder %1$s)', i); end loop;
    r := 'insert'; execute 'insert into h values (null)'; execute 'update h set k = k';
    execute format('insert into h values (%s)', case w when 'bare' then format('%L::%s', v, t) when 'row' then format('row(1, %L::%s)::w1', v, t) when 'array' then format('array[%L::%s]', v, t) else format('row(1, row(1, %L::%s)::w1)::w2', v, t) end);
    execute 'select tableoid::regclass::text from h where k is not null' into r; raise exception using errcode = 'ZZZZZ', message = r;
   exception when others then raise info '% | % | % %', t, w, case sqlstate when 'ZZZZZ' then '' else r || ': ' || sqlstate end, sqlerrm; end;
  end loop; end loop; end $$;
