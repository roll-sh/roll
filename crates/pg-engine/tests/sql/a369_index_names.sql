-- The names in an owner's functions are found by the operation's search path (pg_catalog, pg_temp), when they are bound
-- as when they run: not by the path of who maintains the table.
create role a369_own; create role a369_rd; create schema a369_o authorization a369_own; create schema a369_r authorization a369_rd; grant usage on schema a369_r to public; grant usage on schema a369_o to a369_rd;
set session authorization a369_rd; set search_path = a369_r;
create function say(int) returns text language plpgsql immutable as $$ begin raise notice 'not the owner''s, run as %', current_user; return 'x'; end $$;
create function pg_temp.say(int) returns text language plpgsql immutable as $$ begin raise notice 'a temporary one, run as %', current_user; return 'x'; end $$;
set session authorization a369_own; set search_path = a369_o;
create function say(int) returns text language plpgsql immutable as $$ begin return 'c' || $1; end $$;
create function tag(int) returns text language sql immutable as 'select a369_o.say($1)'; create function tags(int) returns text[] language sql immutable as 'select array[a369_o.say($1)]';
create function span(int) returns int4range language sql immutable as 'select int4range($1, $1 + 1)';
create table item(a int, l int[]); insert into item select g, array[g] from generate_series(1, 3) g;
create index item_b on item (tag(a)); create index item_h on item using hash (tag(a)); create index item_g on item using gin (tags(a)); create index item_p on item (a) where tag(a) <> 'c2';
create statistics item_s on (tag(a)), a from item; create materialized view mv as select a, tag(a) t from item; create unique index mv_a on mv (a);
create table ex(a int, exclude using gist (span(a) with &&)); insert into ex values (1), (2);
grant maintain on item, mv, ex to a369_rd; grant select on item, mv, ex to a369_rd;
-- they work while their names are qualified
set session authorization a369_rd; set search_path = a369_r;
analyze a369_o.item; vacuum full a369_o.item; cluster a369_o.item using item_b; refresh materialized view a369_o.mv; refresh materialized view concurrently a369_o.mv; reindex table a369_o.item; reindex table concurrently a369_o.item; vacuum analyze a369_o.item; analyze a369_o.ex; vacuum full a369_o.ex;
-- and find nothing once they aren't
set session authorization a369_own; set search_path = a369_o;
create or replace function tag(int) returns text language sql immutable as 'select say($1)'; create or replace function tags(int) returns text[] language sql immutable as 'select array[say($1)]';
create or replace function span(int) returns int4range language sql immutable as 'select int4range(length(say($1)), 9)';
-- (Whoever read an index's expression before keeps it as it was: its row in pg_class changes.)
alter index item_b set (fillfactor = 80); alter index item_h set (fillfactor = 80); alter index item_g set (fastupdate = on); alter index item_p set (fillfactor = 80);
set session authorization a369_rd; set search_path = a369_r;
analyze a369_o.item; reindex index a369_o.item_b; reindex index a369_o.item_h; reindex index a369_o.item_g; reindex index a369_o.item_p; vacuum full a369_o.item; cluster a369_o.item using item_b; reindex index concurrently a369_o.item_b; reindex table a369_o.item; vacuum full a369_o.ex; refresh materialized view a369_o.mv; refresh materialized view concurrently a369_o.mv;
-- by a superuser whose path has them
reset session authorization; set search_path = a369_r, public;
analyze a369_o.item; vacuum full a369_o.item; refresh materialized view a369_o.mv;
create index on a369_o.item (a369_o.tag(a)); create index on a369_o.item using gin (a369_o.tags(a)); alter table a369_o.item alter column l type bigint[]; create materialized view a369_o.mv2 as select a369_o.tag(1); alter table a369_o.item add exclude using btree ((a369_o.tag(a)) with =);
-- a function's own search_path is its own
set session authorization a369_own; alter function a369_o.say(int) rename to say2; create or replace function a369_o.tag(int) returns text language sql immutable set search_path = a369_o as 'select say2($1)'; create or replace function a369_o.tags(int) returns text[] language sql immutable set search_path = a369_o as 'select array[say2($1)]';
set session authorization a369_rd; set search_path = a369_r; reindex table a369_o.item; analyze a369_o.item; refresh materialized view a369_o.mv; select * from a369_o.mv order by a; select a from a369_o.item where a369_o.tag(a) = 'c2';
-- a rewrite computes the new rows as its caller, their index entries as the owner
reset session authorization; create function a369_o.who(int) returns text language plpgsql immutable as $$ begin raise notice 'an index value as %', current_user; return 'v' || $1; end $$; grant execute on function a369_o.who(int) to public; alter function a369_o.who(int) owner to a369_own;
create table a369_o.rw(a int); alter table a369_o.rw owner to a369_own; insert into a369_o.rw values (1); create index on a369_o.rw (a369_o.who(a));
create function a369_o.conv(int) returns int language plpgsql as $$ begin raise notice 'a new value as %', current_user = 'a369_own'; return $1; end $$;
alter table a369_o.rw alter column a type int using a369_o.conv(a);
-- an index the rewriting command itself makes, its function named without a schema
set search_path = a369_o, public; create function width(int) returns int4range language plpgsql immutable as $$ begin return int4range($1, $1 + 1); end $$; create function dbl(int) returns int language sql immutable as 'select $1 * 2'; grant execute on all functions in schema a369_o to public;
create table rw2(a int, b int); insert into rw2 values (1, 1), (2, 2); alter table rw2 owner to a369_own; alter table rw2 add exclude using gist (width(a) with &&), alter column b type bigint using b + 1; create unique index rw2_u on rw2 (dbl(a)); alter table rw2 add column c serial, alter column a type int using a + 10; select * from rw2 order by a; insert into rw2 values (11, 1, 1); insert into rw2 values (21, 1, 1);
create table rw3(a int, b int, exclude using gist (width(a) with &&) where (dbl(a) > 2)); insert into rw3 values (1, 1), (1, 1), (2, 2); alter table rw3 alter column b type text; insert into rw3 values (1, 1); insert into rw3 values (2, 2);
reset search_path; drop schema a369_o, a369_r cascade; drop function pg_temp.say(int); drop role a369_own, a369_rd;
