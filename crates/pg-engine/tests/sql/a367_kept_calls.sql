-- SQL functions whose calls stay calls, called many times by one statement: the first calls plan for their arguments, the later ones share a plan.
create function k(int) returns int language plpgsql immutable as 'begin return $1; end';
create function pos(int) returns boolean language sql as 'select $1 > 0';
create function over(int) returns boolean language sql immutable strict as 'select $1 > k(0)';
create function posd(int) returns boolean language sql immutable as 'select pos($1)';
create function tenth(int) returns int language sql immutable strict as 'select 100 / ($1 - k(10)) + pg_catalog.length(k(5)::text)';
create domain d as int check (posd(value)); create domain e as int check (tenth(value) is not null);
create table t(i int, check (over(i)), check (posd(i)));
insert into t select g from generate_series(1, 30) g;
insert into t select 12 - g from generate_series(1, 30) g;
insert into t select nullif(g, 9) from generate_series(1, 30) g;
select count(*), sum(i) from t;
create table u(x d, y e);
insert into u select g, null from generate_series(1, 30) g;
insert into u select 9 - g, null from generate_series(1, 30) g;
insert into u select g, g + 2 from generate_series(1, 30) g;
insert into u select g, 21 - g from generate_series(1, 10) g;
select count(*), sum(x) from u;
-- Beside each other, one in the other, over NULLs, and what fails in each.
select g, tenth(g), over(g - 5), tenth(tenth(g) * 3) from generate_series(1, 9) g;
select tenth(tenth(g + 100) + 4) from generate_series(-20, 0) g;
create function fact(int) returns numeric language sql immutable strict as 'select case when $1 < 2 then 1 else $1 * fact($1 - 1) end';
select g, fact(g) from generate_series(0, 12) g;
create function part(text, int) returns text language sql stable strict as $$ select upper(substr($1, $2, 3)) || coalesce(nullif($1, 'abcdef'), '-') $$;
select part(repeat('abcdef', 1 + g % 2), g) from generate_series(1, 10) g;
create sequence s; create function nxt(int) returns bigint language sql as 'select nextval(''s'') + $1'; create function twice(int) returns bigint language sql strict as 'select nxt($1) + nxt($1)';
select sum(twice(g)), max(g) from generate_series(1, 12) g; select last_value from s;
create function pair(int, out a int, out b text) language sql immutable strict as 'select $1 + k(1), ''v'' || $1';
select pair(g), (pair(g)).b from generate_series(1, 8) g;
create function big(int) returns d language sql immutable strict as 'select $1 + k(1)';
select big(g) from generate_series(1, 8) g; 
-- The function as it is in each statement, settings, and a role that may not call it.
prepare p as select count(*) from generate_series(-10, 20) g where over(g); execute p;
create or replace function k(int) returns int language plpgsql immutable as 'begin return $1 + 5; end'; execute p;
create or replace function over(int) returns boolean language sql immutable strict as 'select $1 < k(0)'; execute p;
set plan_cache_mode = force_custom_plan; execute p; set plan_cache_mode = force_generic_plan; execute p; reset plan_cache_mode;
do $$ declare n int := 0; begin for i in 1..20 loop if over(i) then n := n + 1; end if; end loop; raise notice '%', n; end $$;
-- Functions that call each other: a plan made for one call is gone when the next is made.
create function odd(int) returns boolean language sql immutable strict as 'select null::boolean';
create function even(int) returns boolean language sql immutable strict as 'select case when $1 = 0 then true else odd($1 - 1) end';
create or replace function odd(int) returns boolean language sql immutable strict as 'select case when $1 = 0 then false else even($1 - 1) end';
select count(*), count(*) filter (where e = (g % 10 % 2 = 0)) as even, count(*) filter (where o = (g % 10 % 2 = 1)) as odd from (select g, even(g % 10) e, odd(g % 10) o from generate_series(1, 2000) g offset 0) s;
create table eo(i int, e boolean generated always as (even(i % 7)) stored, o boolean generated always as (odd(i % 7)) stored, check (even(i % 4) <> odd(i % 4)));
insert into eo(i) select generate_series(1, 700); select count(*), count(*) filter (where e = (i % 7 % 2 = 0) and o = (i % 7 % 2 = 1)) as right from eo;
create index on eo (i) where even(i % 10); set enable_seqscan = off; select count(*) from eo where even(i % 10); reset enable_seqscan;
-- The same body under two names, overloads, results of other types and shapes, one after the other in many calls.
create function one(int) returns int language sql immutable strict as 'select $1 + k(0)'; create function two(int) returns int language sql immutable strict as 'select $1 + k(0)';
create function ov(int) returns text language sql immutable strict as 'select ''int '' || $1 + k(1)'; create function ov(bigint) returns text language sql immutable strict as 'select ''big '' || $1 + k(2)'; create function ov(text) returns text language sql immutable strict as 'select ''text '' || $1 || k(3)';
create function duo(int, out a int, out b text) language sql immutable strict as 'select one($1) + k(1), ov($1)'; create function trio(int) returns int[] language sql immutable strict as 'select array[one($1), two($1 + 1), (duo($1)).a]';
create function pick(int) returns text language sql immutable strict as 'select case $1 % 4 when 0 then ov($1) when 1 then ov($1::bigint) when 2 then ov($1::text) else (duo($1)).b end';
select md5(string_agg(concat_ws('|', one(g), two(g), ov(g), ov(g::bigint), ov(g::text), duo(g), trio(g), pick(g)), ',' order by g)) from generate_series(1, 1500) g;
select g, one(g), two(g), ov(g), ov(g::bigint), ov(g::text), duo(g), trio(g), pick(g) from generate_series(1, 9) g;
-- The search path, SET, the owner, and functions made anew between and inside statements.
create schema s1; create schema s2; create function s1.wh() returns text language plpgsql immutable as 'begin return ''s1''; end'; create function s2.wh() returns text language plpgsql immutable as 'begin return ''s2''; end';
create function here(int) returns text language plpgsql immutable as 'begin return wh() || $1; end'; create function there(int) returns text language sql immutable strict as 'select here($1) || here(0)';
create function there1(int) returns text language sql immutable strict set search_path = s1, public as 'select there($1)'; create function there2(int) returns text language sql immutable strict set search_path = s2, public as 'select there($1)';
set search_path = s1, public; select min(there(g)), max(there(g)), count(distinct there1(g) || there2(g)), min(there1(g) || there2(g)) from generate_series(1, 200) g;
set search_path = s2, public; select min(there(g)), max(there(g)), count(distinct there1(g) || there2(g)), min(there1(g) || there2(g)) from generate_series(1, 200) g; reset search_path;
create role a367_kept; create function who(int) returns name language plpgsql immutable as 'begin return current_user; end'; create function asks(int) returns text language sql immutable strict as 'select who($1) || $1 % 2'; create function asd(int) returns text language sql immutable strict security definer as 'select asks($1)'; alter function asd(int) owner to a367_kept;
select count(*) filter (where asks(g) = current_user || g % 2), count(*) filter (where asd(g) = 'a367_kept' || g % 2) from generate_series(1, 200) g;
drop function asd(int); drop role a367_kept;
do $$ declare a int; b int; begin for r in 1..3 loop select count(*) filter (where one(g) = g + k(0)), count(distinct two(g)) into a, b from generate_series(1, 60) g; raise notice '% % %', r, a, b;
execute format('create or replace function k(int) returns int language plpgsql immutable as ''begin return $1 + %s; end''', r * 10); end loop; end $$;
create function redo(int) returns int language plpgsql as $$ begin if $1 = 30 then create or replace function one(int) returns int language sql immutable strict as 'select -$1 - k(0)'; end if; return $1; end $$;
select one(5), two(5); select count(redo(g)) from generate_series(1, 60) g; select one(5), two(5);
-- a STRICT function isn't run with a NULL among its arguments, one its body wouldn't mind or never reads
create function minds(int, int) returns text language sql immutable strict as 'select coalesce($1::text, ''none'') || coalesce($2::text, ''none'') || k(1)';
create function first_only(int, int) returns int language sql immutable strict as 'select $1 + k(1)';
create table some_null (a int, b int);
insert into some_null values (1, 2), (null, 3), (4, null), (null, null), (5, 6);
select a, b, minds(a, b), first_only(a, b), first_only(a, coalesce(b, 0)) from some_null order by a, b;
do $$ declare r record; begin for r in select * from some_null order by a, b loop raise notice '% %', coalesce(minds(r.a, r.b), 'NULL'), coalesce(first_only(r.a, r.b)::text, 'NULL'); end loop; end $$;
drop table some_null;
drop function minds(int, int);
drop function first_only(int, int);
