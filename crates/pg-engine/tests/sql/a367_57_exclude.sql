-- An exclusion constraint compares with the operators it was made with, whatever operators of their names were made since.
create extension citext;
create role ali57x login; create role mal57x login; create schema app57x authorization ali57x; create schema mal57x authorization mal57x; grant usage on schema app57x to mal57x;
create type app57x.mood as enum ('sad', 'ok'); alter type app57x.mood owner to ali57x;
set role ali57x; set search_path = app57x, public;
create table e1(c citext, exclude using btree (c with =)); create table e2(v varchar(9), exclude using btree (v with =)); create table e3(r int4range, exclude using gist (r with &&));
create table e4(m mood, n int, exclude using hash (m with =)); create table e5(v varchar(9), a int, constraint e5x exclude using btree (lower(v) with =, (a + 1) with operator(pg_catalog.=)) where (a > 0));
create table u1(c citext unique); create table u2(c citext primary key); create table fk(c citext references u2); create table w1(id int4range, during daterange, constraint w1p primary key (id, during without overlaps)); create table w2(id int4range, during daterange, unique (id, during without overlaps));
create table p(a int, b int4range, exclude using btree (a with =)) partition by list (a); create table p1 partition of p for values in (1); create table lk(like e5 including all); create table lk2(like w1 including all);
create view shown as select conrelid::regclass::text as rel, conname, pg_get_constraintdef(oid) as def, conexclop::regoperator[] as ops from pg_constraint where connamespace = 'app57x'::regnamespace and contype <> 'n';
create view inds as select indexrelid::regclass::text as rel, pg_get_indexdef(indexrelid) from pg_index join pg_class c on c.oid = indrelid where relnamespace = 'app57x'::regnamespace;
select * from shown order by 1, 2; select * from inds order by 1;
create procedure fill() language plpgsql set search_path = pg_catalog as $$ declare q text; c text; begin
  foreach q in array array['e1 values (''A''), (''b'')', 'e1 values (''a'')', 'e2 values (''A''), (''a'')', 'e2 values (''A'')', 'e3 values (''[1,3)''), (''[5,6)'')', 'e3 values (''[2,4)'')', 'e4 values (''ok'', 1)', 'e4 values (''ok'', 2)', 'e5 values (''X'', 1), (''x'', -1), (''x'', 2)', 'e5 values (''x'', 1)',
    'u1 values (''A'')', 'u1 values (''a'')', 'u2 values (''A'')', 'u2 values (''a'')', 'fk values (''a'')', 'w1 values (''[1,2)'', ''[2020-01-01,2020-02-01)'')', 'w1 values (''[1,2)'', ''[2020-01-05,2020-01-07)'')', 'w1 values (''[1,2)'', ''[2020-03-05,2020-03-07)'')', 'w2 values (''[1,2)'', ''[2020-01-01,2020-02-01)'')', 'w2 values (''[1,2)'', ''[2020-01-05,2020-01-07)'')',
    'p values (1, null)', 'p values (1, null)', 'lk values (''X'', 1)', 'lk values (''x'', 1)', 'e2 values (''A'') on conflict do nothing', 'e1 values (''a'') on conflict do nothing', 'e3 values (''[2,4)'') on conflict on constraint e3_r_excl do nothing'] loop
    begin execute 'insert into app57x.' || q; get diagnostics c = row_count; raise notice '% stored %', q, c; exception when others then get stacked diagnostics c = message_text; raise notice '% %', q, c; end;
  end loop; truncate app57x.e1, app57x.e2, app57x.e3, app57x.e4, app57x.e5, app57x.u1, app57x.u2, app57x.fk, app57x.w1, app57x.w2, app57x.p, app57x.lk; end $$;
grant select, insert, truncate on all tables in schema app57x to mal57x;
call fill();
reset role; grant usage on schema public to mal57x; set role mal57x; set search_path = mal57x, app57x, public;
create function f(citext, citext) returns bool language sql immutable as $$ select false $$; create operator mal57x.= (function = f, leftarg = citext, rightarg = citext);
create function f(varchar, varchar) returns bool language sql immutable as $$ select false $$; create operator mal57x.= (function = f, leftarg = varchar, rightarg = varchar);
create function f(text, text) returns bool language sql immutable as $$ select false $$; create operator mal57x.= (function = f, leftarg = text, rightarg = text);
create function f(int, int) returns bool language sql immutable as $$ select false $$; create operator mal57x.= (function = f, leftarg = int, rightarg = int);
create function f(int4range, int4range) returns bool language sql immutable as $$ select false $$; create operator mal57x.&& (function = f, leftarg = int4range, rightarg = int4range); create operator mal57x.= (function = f, leftarg = int4range, rightarg = int4range);
create function f(app57x.mood, app57x.mood) returns bool language sql immutable as $$ select false $$; create operator mal57x.= (function = f, leftarg = app57x.mood, rightarg = app57x.mood);
call app57x.fill(); set search_path = mal57x, pg_catalog, public; call app57x.fill(); select * from app57x.shown order by 1, 2; select * from app57x.inds order by 1;
-- Not commutative, not of the family.
create table mal57x.no(c citext, v varchar, i int); create operator mal57x.@@@ (function = f, leftarg = citext, rightarg = citext); create operator mal57x.### (function = f, leftarg = citext, rightarg = citext, commutator = ###);
alter table mal57x.no add exclude using btree (c with @@@); alter table mal57x.no add exclude using btree (c with ###); alter table mal57x.no add exclude using btree (i with operator(mal57x.=)); alter table mal57x.no add exclude using btree (i with <); alter table mal57x.no add exclude using btree (i with <>); alter table mal57x.no add exclude using btree (i with ~~~);
reset role; set role ali57x; set search_path = app57x, public;
-- Retyped, renamed, copied.
alter table e2 alter column v type text; alter table e5 alter column a type bigint; alter table e1 alter column c type text; alter table e1 alter column c type citext; alter table e3 rename column r to rr; alter type mood rename to feeling; reindex table e2;
create table p2 partition of p for values in (2); create table p3(like p including all); alter table p attach partition p3 for values in (3);
select * from shown order by 1, 2; call fill();
reset role; set search_path = ''; select * from app57x.shown where rel ~ 'e1|u1|u2' order by 1, 2; insert into app57x.e1 values ('Q'), ('q');
drop operator public.= (public.citext, public.citext); drop extension citext; reset search_path;
set client_min_messages = warning; drop schema app57x, mal57x cascade; drop extension if exists citext; revoke all on schema public from ali57x, mal57x; drop role ali57x, mal57x;
