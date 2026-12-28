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
set client_min_messages = error; drop schema a370_al cascade;
