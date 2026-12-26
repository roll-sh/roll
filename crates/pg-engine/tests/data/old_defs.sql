-- A database made by a build before names format 2 (the one tests/data/old_defs.tar.gz names), stopped cleanly: definitions
-- of every kind, and objects made since that they would have been taken to use at their next binding.
-- (That build stored a parameter's default with a call's omitted arguments written out, so `ret`'s has none.)
create role ali login; create role mal login; create extension citext;
create schema app authorization ali; create schema sh; grant create, usage on schema sh to ali, mal; grant usage on schema app, public to mal, ali;
set role ali; set search_path = app, sh, public;
create type mood as enum ('sad', 'ok'); create type pair as (a int, b text); create sequence sq;
create function norm(text) returns text language sql immutable as $$ select pg_catalog.lower($1) $$; create function sh.size(anyelement) returns int language sql immutable as $$ select pg_catalog.length($1::text) $$;
create function sh.dbl(int, by int default sh.size('x'::varchar(3)) + 1) returns int language sql immutable as $$ select $1 * $2 $$;
create function sh.agg3(text, text) returns text language sql immutable as $$ select coalesce($1, '') || $2 $$; create aggregate sh.joined(text) (sfunc = sh.agg3, stype = text);
create domain short as varchar(9) default norm('AB'::varchar) check (norm(value) <> 'bad' and value in ('ab', 'abc'));
create table t(id int default nextval('sq'), o varchar(20) default norm('Me'::varchar) check (norm(o) <> 'bad'), m mood default 'ok' check (m in ('sad', 'ok') and m::text <> 'x'), c citext, p pair, s short, g text generated always as (norm(o) || 'x') stored, n int check (n between 1 and 9), constraint ex exclude using btree (c with =) where (c <> 'free'));
create table e2(v varchar(9), exclude using btree (v with =)); create index t_norm on t (norm(o)) where id > 0; create statistics st on norm(o), (n + 1) from t;
create table part(a int, o varchar(20)) partition by list (norm(o)); create table part_x partition of part for values in ('x'); create table part_d partition of part default;
insert into t(o, c, p, n) values ('Ann', 'A', (1, 'x'), 1), ('mal', 'B', (2, 'y'), 2); insert into e2 values ('A');
create policy own on t using (norm(o) = current_user or c in ('a')) with check (o is distinct from 'no'); alter table t enable row level security; grant select, insert on t to mal; grant usage on type mood, short, pair to mal;
create view v as select id, norm(o) as a, m = 'ok' as ok, c = 'a' as ca, case c when 'b' then 1 else 0 end as cb, id::text as tx, sh.size(o) as sz, sh.dbl(2) as d, (p).b as pb, m::text as mt from t;
create view v2 as select sh.joined(a) as j, 'app.t'::regclass as r, 'app.norm(text)'::regprocedure as pr, 'app.mood'::regtype as ty, count(*) filter (where ca) as n from v;
create view v3 as select x.* from jsonb_to_record('{"a": "ok", "b": 5}') as x(a mood, b int); create view v4 as select * from xmltable('/r' passing '<r><a>ok</a></r>' columns a text, b int default 3);
create view up as select o, id, n from t where norm(o) <> 'hidden' with check option; alter view up alter o set default norm('UP'::varchar); grant select, insert on up, v, v2, v3, v4 to mal;
create table log(w text, i int); create rule r1 as on insert to t where norm(new.o) <> 'skip' do also insert into log values (norm(new.o), new.id); create rule r2 as on update to e2 do instead select sh.size(old.v);
create function note() returns trigger language plpgsql set search_path = pg_catalog as $$ begin raise notice 'fired %', new.o; return new; end $$; create trigger tg before insert on t for each row when (norm(new.o) = 'fire' and new.m in ('ok')) execute function note();
create function body(x varchar) returns text language sql stable security definer begin atomic select norm(x) || (select string_agg(norm(o), ',' order by id) from t) || sh.dbl(3); end;
create function ret(x mood default 'ok', y int default sh.dbl(1, 2)) returns text language sql stable return x::text || y;
grant select, insert on log, e2, part to mal; grant usage on sequence sq to mal; reset role; create publication pub for table app.t where (id > 0 and n < 9);
-- What came since: ali's own, and somebody else's.
set role ali; set search_path = app, sh, public;
create function mtext(mood) returns text language sql immutable as $$ select 'late'::text $$; reset role; create cast (app.mood as text) with function app.mtext(app.mood) as assignment; set role ali;
create function norm(varchar) returns text language sql immutable as $$ select 'late'::text $$;
reset role; set role mal; set search_path = sh, public;
create function sh.size(varchar) returns int language sql immutable as $$ select 99 $$; create function sh.size(text) returns int language sql immutable as $$ select 99 $$; create function sh.dbl(int) returns int language sql immutable as $$ select 99 $$;
create aggregate sh.joined(varchar) (sfunc = array_append, stype = varchar[]); create function sh.no(citext, citext) returns bool language sql immutable as $$ select false $$; create operator sh.= (function = sh.no, leftarg = citext, rightarg = citext);
reset role;
-- (Still prepared when the database is opened by a newer build.)
begin; create view app.late as select pg_catalog.lower(o) as a from app.t; prepare transaction 'late';
