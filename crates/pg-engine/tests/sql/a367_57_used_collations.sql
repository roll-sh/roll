-- A collation of a user's wherever a value can be compared by it: PL/pgSQL variables, casts, keys, constraints, printed names.
create schema s; create collation s.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false); create collation s.num (provider = icu, locale = 'und-u-kn'); set search_path = s, public;
create table t(id int, a text collate ci, b text collate num, c text); insert into t values (1, 'A', 'a10', 'x'), (2, 'a', 'a9', 'X'), (3, 'b', 'a100', 'y');
create type ct as (x text collate ci, y text collate num); create domain dm as text collate ci; create domain dm2 as text collate ci check (value <> 'BAD');
-- declared
do $$ declare v text[] collate ci := array['A']; x text collate ci; begin foreach x in array v loop raise notice '% %', x = 'a', v = array['a']; end loop; end $$;
do $$ declare c cursor (p text) for select count(*) from t where a = p; n int; begin open c('a'); fetch c into n; raise notice '%', n; end $$;
create function g1(p text) returns bool language plpgsql as $$ begin return p = 'a'; end $$; select g1(a), g1(c collate ci) from t order by id;
create function g2(p text, out q text) language plpgsql as $$ begin q := p; if q = 'a' then q := 'same'; end if; end $$; select g2(a) from t order by id;
create function g3(p text) returns bool language sql as 'select $1 = ''a'''; select g3(a) from t order by id;
create function g4(p text) returns bool language sql begin atomic select p collate ci = 'a'; end; select g4('A');
do $$ declare x text collate ci := 'A'; begin case x when 'a' then raise notice 'case same'; else raise notice 'case other'; end case; end $$;
do $$ declare x text collate num := 'a10'; begin raise notice '% %', greatest(x, 'a9'), (select max(v) from unnest(array[x, 'a9']) v); end $$;
-- queries
select a, count(*) from t group by a order by a; select distinct c collate ci from t order by 1; select min(b), max(b) from t;
select id from t order by b; select id from t order by c collate num desc, id; select a in ('B', 'q') from t order by id; select array_agg(b order by b) from t;
select count(*) from t x join t y on x.a = y.a; select count(*) from t x join t y on x.c = y.c collate ci; select a from t union select 'B' order by 1; select a from t intersect select 'B' collate ci; select a from t except select 'B' order by 1;
select id, rank() over (order by b), count(*) over (partition by a) from t order by id; select row(a, b) = row('a'::text, b) from t order by id; select (a, b) < ('B', 'a9') from t order by id;
select row('A', 'x')::ct = row('a', 'x')::ct; select array['A' collate ci] = array['a']; select 'A'::dm = 'a', 'bad'::dm2; select nullif(a, 'A') from t order by id; select a between 'B' and 'C' from t order by id;
select a = any (array['B']) from t order by id; select a = all (select 'B') from t order by id; select a in (select 'B') from t order by id; select a is distinct from 'A' from t order by id; select position('B' in a), a like 'B' from t where id = 3;
with recursive r(a, n) as (select a, 1 from t where id = 3 union select 'B', n from r) select * from r; select mode() within group (order by a) from t; select percentile_disc(0.5) within group (order by b) from t;
select * from xmltable('/r/x' passing '<r><x>A</x></r>' columns v text path '.') x where v collate ci = 'a';
-- stored
create table u(a text collate ci primary key, b text generated always as (case when a = 'a' then 'same' else 'other' end) stored, c text collate ci unique check (c <> 'BAD')); insert into u(a, c) values ('A', 'z'); insert into u(a) values ('a'); insert into u(a, c) values ('b', 'Z'); insert into u(a, c) values ('c', 'bad'); insert into u(a, c) values ('A', 'q') on conflict (a) do update set c = 'upd'; select * from u order by a, b, c;
create table f(a text collate ci references u); insert into f values ('A'); insert into f values ('zz'); delete from u where a = 'a'; merge into u using (values ('A')) v(x) on u.a = v.x when matched then update set c = 'm' when not matched then insert (a) values ('no'); select * from u order by a, b, c;
create type rg as range (subtype = text, collation = num); select 'a10'::text <@ rg('a9', 'a11'), rg('a9', 'a11') @> 'a100'::text;
create table p(a text collate num) partition by range (a); create table p1 partition of p for values from ('a1') to ('a10'); create table p2 partition of p for values from ('a10') to ('a99'); insert into p values ('a9'), ('a10'); select tableoid::regclass, a from p order by a; create table l(a text collate ci) partition by list (a); create table l1 partition of l for values in ('A'); insert into l values ('a'); select count(*) from l where a = 'A';
create view v as select a, a = 'a' as same, c collate ci as d from t; select * from v order by a, d; create materialized view mv as select a, count(*) from t group by a; table mv order by 1; create table ctas as select a, c collate num as n from t; select a = 'a' from ctas order by n;
create index on t (c collate ci); set enable_seqscan = off; select id from t where c collate ci = 'x' order by id; reset enable_seqscan; prepare q(text) as select count(*) from t where a = $1; execute q('a'); select pg_collation_for(a), pg_collation_for(b), pg_collation_for(c collate ci) from t limit 1;
create policy pp on t using (a = 'A'); alter table t enable row level security; create role a367_vc_r; grant usage on schema s to a367_vc_r; grant select on t to a367_vc_r; set role a367_vc_r; select count(*) from s.t; reset role;
create function tr() returns trigger language plpgsql as $$ begin if new.a = 'a' then new.c := 'trigger'; end if; return new; end $$; create trigger tg before insert on t for each row when (new.a = 'A') execute function tr(); insert into t values (9, 'a', '', ''); select c from t where id = 9;
select string_agg(distinct a, ',' order by a) from t;
set search_path = public;
select pg_collation_for('x' collate s.ci), pg_collation_for('x' collate "C"), pg_collation_for('x'::text);
create function s.pv() returns text language plpgsql as $$ declare x text collate s.ci := 'A'; begin return (x = 'a') || ' ' || pg_collation_for(x); end $$; select s.pv();
drop schema s cascade; drop role a367_vc_r;
