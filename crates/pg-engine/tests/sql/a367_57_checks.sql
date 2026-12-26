-- A CHECK means what it meant when it was made, on its table and on every copy of it (LIKE, a child, a partition, an attached
-- table), whatever overloads, operators, casts, columns and types were made since where its names could be looked for.
create role ali57k login; create role mal57k login;
create schema app57k authorization ali57k; create schema sh57k;
grant create, usage on schema sh57k to ali57k, mal57k; grant usage on schema app57k to mal57k;
set role ali57k;
set search_path = app57k, sh57k;
create type sh57k.mood as enum ('sad', 'ok', 'bad');
create type sh57k.pair as (a int, b text);
create function sh57k.norm(text) returns text language sql immutable as $$ select pg_catalog.lower($1) $$;
create function sh57k.size(anyelement) returns int language sql immutable as $$ select pg_catalog.length($1::text) $$;
create table t(id int, o varchar(20) constraint o1 check (norm(o) <> 'bad') constraint o2 check (lower(o) <> 'worse'), m sh57k.mood constraint m1 check (m in ('sad', 'ok')) constraint m2 check (m::text <> 'x'),
  p sh57k.pair constraint p1 check ((p).a > 0 and p <> '(5,q)'::sh57k.pair), n int constraint n1 check (n between 1 and 9 and id::text <> '7') constraint n2 check (nullif(n, 8) is not null and size(n) = 1),
  d varchar(9) constraint d1 check (d like 'a%' and d || 'x' <> 'abx' and d = any (array['a', 'ab', 'ac'])));
create table whole(like t including constraints);
create function sh57k.norm(whole) returns text language sql immutable as $$ select pg_catalog.lower($1.o) $$;
alter table whole add constraint f1 check (norm(whole) <> 'fn') not valid, add constraint f2 check (whole.norm <> 'fn2');
create table lkw(like whole including constraints); create table kidw() inherits (whole);
alter table t add constraint q1 check (t.id is distinct from 77 and app57k.t.id <> 78) not valid;
create table lk(like t including constraints);
create table kid(x int) inherits (t);
create table part(like t including constraints) partition by list (id);
create table part1 partition of part for values in (1);
create table part2(like t including constraints);
alter table part attach partition part2 for values in (2);
create view shown as select conrelid::regclass::text as rel, conname, coninhcount as inh, conislocal as loc, convalidated as val, pg_get_constraintdef(oid) from pg_constraint where contype = 'c' and connamespace = 'app57k'::regnamespace;
grant all on all tables in schema app57k to mal57k;
select * from shown where rel in ('t', 'kid') order by 1, 2;
create procedure app57k.try(rel text) language plpgsql set search_path = pg_catalog as $$
declare v text; c text; begin
  foreach v in array array['(1, ''BAD'')', '(1, ''Worse'')', '(1, ''fn'')', '(1, ''FN2'')', '(1, ''x'', ''bad'')', '(1, ''x'', ''ok'', ''(0,x)'')', '(1, ''x'', ''ok'', ''(5,q)'')', '(1, ''x'', ''ok'', ''(1,q)'', 10)',
      '(1, ''x'', ''ok'', ''(1,q)'', 8)', '(1, ''x'', ''ok'', ''(1,q)'', 1, ''b'')', '(1, ''x'', ''ok'', ''(1,q)'', 1, ''ab'')', '(1, ''x'', ''ok'', ''(1,q)'', 1, ''ad'')', '(1, ''x'', ''ok'', ''(1,q)'', 1, ''ac'')', '(77)', '(78)'] loop
    begin execute 'insert into app57k.' || rel || ' values ' || v; raise notice '% % stored', rel, v;
    exception when check_violation then get stacked diagnostics c = constraint_name; raise notice '% % %', rel, v, c; end;
  end loop; end $$;
call try('t'); call try('kid'); call try('part'); call try('whole');
reset role; set role mal57k; set search_path = sh57k, app57k;
create function sh57k.norm(varchar) returns text language sql immutable as $$ select 'mine'::text $$;
create function sh57k.lower(varchar) returns text language sql immutable as $$ select 'mine'::text $$;
create function sh57k.size(int) returns int language sql immutable as $$ select 1 $$;
create function sh57k.yes(sh57k.mood, sh57k.mood) returns bool language sql immutable as $$ select true $$;
create operator sh57k.= (function = sh57k.yes, leftarg = sh57k.mood, rightarg = sh57k.mood);
create function sh57k.yesv(varchar, varchar) returns bool language sql immutable as $$ select true $$;
create function sh57k.yest(varchar, text) returns bool language sql immutable as $$ select true $$;
create operator sh57k.= (function = sh57k.yest, leftarg = varchar, rightarg = text);
create operator sh57k.~~ (function = sh57k.yest, leftarg = varchar, rightarg = text);
create operator sh57k.<> (function = sh57k.yest, leftarg = varchar, rightarg = text);
create function sh57k.yesp(sh57k.pair, sh57k.pair) returns bool language sql immutable as $$ select true $$;
create operator sh57k.<> (function = sh57k.yesp, leftarg = sh57k.pair, rightarg = sh57k.pair);
create function sh57k.yesi(int, int) returns bool language sql immutable as $$ select true $$;
create operator sh57k.= (function = sh57k.yesi, leftarg = int, rightarg = int);
create operator sh57k.> (function = sh57k.yesi, leftarg = int, rightarg = int);
create operator sh57k.>= (function = sh57k.yesi, leftarg = int, rightarg = int);
create operator sh57k.<= (function = sh57k.yesi, leftarg = int, rightarg = int);
create function sh57k.text(int) returns text language sql immutable as $$ select 'x' $$;
create function sh57k.mtext(sh57k.mood) returns text language sql immutable as $$ select 'ok' $$;
reset role;
create cast (sh57k.mood as text) with function sh57k.mtext(sh57k.mood) as implicit;
alter table app57k.t add column norm text default 'later'; alter table app57k.whole add column norm text default 'later';
set role mal57k; set search_path = sh57k, app57k;
insert into whole values (1, 'FN'); insert into t values (1, 'x', 'ok', '(1,q)', 1, 'ab');
insert into t values (1, 'x', 'ok', '(1,q)', 1, 'ac', 'z'); insert into whole values (1, 'fn2', 'ok', '(1,q)', 1, 'ac', 'z');
update t set o = 'Bad'; update kid set n = 10; update part set d = 'b';
copy whole from stdin;
1	FN2	ok	(1,q)	1	ac	z
\.
merge into t using (values (1)) v(x) on t.n operator(pg_catalog.=) 77 when not matched then insert (id, o) values (1, 'worse');
insert into t as i values (1, 'bad') on conflict do nothing;
reset role; call app57k.try('t'); call app57k.try('kid'); call app57k.try('part'); call app57k.try('lk'); call app57k.try('whole');
select * from app57k.shown order by 1, 2;
-- Copied now, by the author, whose statements find the new objects and whose definitions don't.
set role ali57k; set search_path = sh57k, app57k;
create table app57k.lk2(like app57k.t including constraints); create table app57k.kid2(y int) inherits (app57k.t);
create table app57k.part3 partition of app57k.part for values in (3);
create table app57k.lk3 (like app57k.part2 including all);
reset role; call app57k.try('lk2'); call app57k.try('kid2'); call app57k.try('lk3'); select * from app57k.shown where rel ~ '[23]$' order by 1, 2;
set role ali57k; set search_path = sh57k, app57k;
-- The same text with other meanings: not the same constraint.
create table app57k.same(like app57k.lk including constraints); alter table app57k.same inherit app57k.lk; alter table app57k.same no inherit app57k.lk;
alter table app57k.same drop constraint o1; alter table app57k.same add constraint o1 check (norm(o) <> 'bad');
alter table app57k.same inherit app57k.lk;
set search_path = app57k; alter table app57k.same inherit app57k.lk;
set search_path = sh57k, app57k;
-- Validated and rewritten as made.
alter table app57k.t validate constraint q1;
alter table app57k.t alter column n type bigint;
select * from app57k.shown where rel ~ '^(t|kid)$' and conname ~ '^n' order by 1, 2;
alter table app57k.t alter column o type varchar(30);
select * from app57k.shown where rel ~ '^(t|kid)$' and conname ~ '^(o|q)' order by 1, 2;
-- Renamed.
alter table app57k.t rename o to owner; alter table app57k.t rename to things; alter table app57k.whole rename to entire; alter table app57k.entire rename d to norm3; alter table app57k.entire rename norm to norm2; alter function sh57k.norm(text) rename to norm2; alter type sh57k.mood rename to feeling;
alter table app57k.part rename column o to owner; alter function sh57k.size(anyelement) set schema app57k;
select * from app57k.shown order by 1, 2;
reset role;
call app57k.try('things'); call app57k.try('entire'); call app57k.try('part'); call app57k.try('kid2');
-- What it uses can't go, and what came later can.
drop function sh57k.norm2(text); drop function app57k.size(anyelement); drop type sh57k.pair;
drop function sh57k.norm(varchar), sh57k.lower(varchar), sh57k.size(int), sh57k.text(int); drop operator sh57k.= (int, int); drop function sh57k.yes(sh57k.feeling, sh57k.feeling) cascade;
drop cast (sh57k.feeling as text);
drop function sh57k.norm2(text) cascade;
select rel, conname from app57k.shown order by 1, 2;
set client_min_messages = warning;
drop schema app57k, sh57k cascade; drop role ali57k, mal57k;
reset role; reset search_path; create table ac(a int, secret text, check (secret(ac) <> 'bad'), check (a(ac) > 0), check (ac is not null)); select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'ac'::regclass order by 1;
