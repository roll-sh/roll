-- a literal beside an array of a type with a length takes the type, not the length, and so does the result
create schema a370_al; set search_path = a370_al; create table t (v varchar(2)[], c char(4)[], n numeric(4,1)[], b bit(3)[]); insert into t values ('{aa}', '{aa}', '{1.5}', '{101}');
select array_append(v, 'qqqq'), array_prepend('qqqq', v), array_replace(v, 'aa', 'qqqq'), array_cat(v, '{qqqq}'), v || 'qqqq'::varchar, v || '{qqqq}' from t;
select array_append(c, 'q'), array_prepend('q', c), array_replace(c, 'aa', 'q'), array_cat(c, '{q}'), array_position(c, 'aa'), array_remove(c, 'aa') from t;
select octet_length((array_append(c, 'q'))[2]), octet_length((array_append(c, 'q'))[1]) from t;
select array_append(n, 2.55), array_replace(n, 1.5, 2.55), array_cat(n, '{2.55}') from t;
select array_append(b, '1111'), array_prepend('1', b), array_replace(b, '101', '1') from t;
create view w as select array_append(v, 'qqqq') a, array_cat(c, '{q}') b, array_append(n, 1) c from t; select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'w'::regclass and attnum > 0 order by attnum; select * from w; select pg_get_viewdef('w');
create table t2 as select array_append(v, 'qqqq') a, array_append(c, 'q') b from t; select * from t2; select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 't2'::regclass and attnum > 0 order by attnum;
update t set v = array_append(v, 'qqqq'); update t set v = array_append(v, 'q'), c = array_append(c, 'q'); select v, c, octet_length(c[2]) from t;
create function f(anycompatiblearray, anycompatible) returns anycompatiblearray language sql as $$ select $1 || $2 $$; select f(v, 'qqqq'), f(c, 'q'), f(n, 2.55) from t;
create function g(anycompatible, anycompatible) returns anycompatible language sql as $$ select $2 $$; select g('a'::varchar(1), 'bbb'), g('a'::char(3), 'b') || '|', g(1.5::numeric(3,1), 2.555);
create function h(anyelement, anyelement) returns anyelement language sql as $$ select $2 $$; create function k(anyarray, anyelement) returns anyelement language sql as $$ select $2 $$; select h('a'::varchar(1), 'bbb'), h('a'::char(3), 'b') || '|', h(1.5::numeric(3,1), 2.555), k(v, 'qqqq'), octet_length(k(c, 'q')) from t;
create function hp(anycompatible, anycompatible) returns anycompatible language plpgsql as $$ begin return $2; end $$; select hp('a'::varchar(1), 'bbb'), hp('a'::char(3), 'b') || '|';
select width_bucket('b'::char(3), array['a','b','c']::char(3)[]), width_bucket(2.55, array[1.5, 2.5]::numeric(4,1)[]);
-- a domain has its length: what stands beside one takes the domain
create domain dn as numeric(4,1); create domain dv as varchar(2); create domain dc as char(4); create domain dt as timestamp(0); create domain db as bit(3); create table d (n dn[], v dv[], c dc[], t dt[], b db[], n1 dn, c1 dc); insert into d values ('{1.5}', '{aa}', '{aa}', '{2020-01-01 00:00:01}', '{101}', 1.5, 'x');
select array_append(n, '2.55')::text, array_prepend('2.55', n)::text, (n || '{2.55}')::text, array_position(n, '1.54'), array_remove(n, '1.54')::text, array_replace(n, '1.54', '2.55')::text from d;
select array_append(n, 2.55), array_append(n, 2.55::dn), array_append(n, n1), array_cat(n, array[2.55]) from d;
select array_append(v, 'qqqq') from d; select v || 'qqqq'::varchar from d; select array_append(b, '1111') from d;
select array_append(c, 'q')::text, octet_length((array_append(c, 'q'))[2]), array_append(t, '2020-01-01 00:00:01.7')::text from d;
select g(n1, '2.55'), h(n1, '2.55'), g(c1, 'q') || '|', h(c1, 'q') || '|', k(n, '2.55') from d; select f(n, '2.55')::text from d;
select g(n1, 2.55), g(n1, 2.55::numeric) from d;
create domain da as varchar(2)[]; create table e (a da); insert into e values ('{aa}'); select array_append(a, 'qqqq') from e;
create table cc (c char(4)); insert into cc values ('ab'); create table x2 as select g(c, c) a, hp(c, c) c from cc; select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'x2'::regclass and attnum > 0 order by attnum;
-- a length that is no domain's isn't kept in a body either
create table l (v varchar(2), va varchar(2)[], c char(4)); insert into l values ('a', '{aa}', 'ab'); create function b1(anycompatiblearray) returns anycompatiblearray language sql as $$ select array_append($1, '7777') $$; create function b2(anyelement) returns anyarray language sql as $$ select array_append(array[$1], '7777') $$;
select b1(va), b2(v) from l; select b1(array['aa']::dv[])::text; select b1(n)::text from (select '{1.5}'::numeric(2,1)[] n) q; select b1(n)::text from (select '{1.5}'::dn[] n) q;
create function vf(anyelement, variadic anyarray) returns anyarray language sql as $$ select $1 || $2 $$; create function vg(anycompatible, variadic anycompatiblearray) returns anycompatiblearray language sql as $$ select $1 || $2 $$; select vf('a'::varchar(2), 'qqqq', 'r'), vg('a'::varchar(2), 'qqqq', 'r'); select vf('a'::dv, 'qqqq', 'r')::text; select vf('a'::dv, 'q', 'r')::text; select vg('a'::dv, 'qqqq')::text; create function vp(anyelement, variadic anyarray) returns anyarray language plpgsql as $$ begin return $1 || $2; end $$; select vp('a'::dv, 'qqqq')::text; select vp(v, 'qqqq')::text, vf(v, variadic va), vf(v, 'qqqq') from l;
set client_min_messages = error; drop schema a370_al cascade;
