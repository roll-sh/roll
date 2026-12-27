-- What a stored definition names was decided when it was made: nothing on the caller's search_path stands for it, whatever it is called.
create role a367_57_mal login;
create schema a367_57 authorization a367_57_mal;
create schema a367_57_mine authorization a367_57_mal;
set search_path = a367_57, public;
create table seen(w text, v text);
create function a367_57.note(w text, v text) returns bool language plpgsql as $$ begin raise notice '%: %', w, v; return true; end $$;
create type a367_57.mood as enum ('sad', 'ok');
create table docs(owner name, x text, n int, m mood default 'ok');
insert into docs values ('postgres', 'secret', 1), ('a367_57_mal', 'mine', 2);
grant select, insert, update, delete on docs to a367_57_mal;
-- one policy a table, each held by one kind of name
create table p_rel(x text); create policy p on p_rel using (exists (select from pg_roles where rolname = current_user and rolsuper));
create table p_fun(x text); create policy p on p_fun using (starts_with(x, 'nothing'));
create table p_op(x name); create policy p on p_op using (x = 'nothing'::name);
create table p_opq(x name); create policy p on p_opq using (x operator(pg_catalog.=) 'nothing'::name);
create table p_cast(x text); create policy p on p_cast using (x::name = 'nothing'::name);
create table p_type(x text); create policy p on p_type using (x::varchar(3) = 'nothing');
create table p_coll(x text); create policy p on p_coll using (x collate "C" < 'A');
create table p_agg(x text); create policy p on p_agg using ((select count(*) from (values (1)) v(a)) = 0);
create table p_in(x name); create policy p on p_in using (x in ('nothing', 'none'));
create table p_like(x text); create policy p on p_like using (x like 'nothing%');
do $$ declare t text; begin foreach t in array array['p_rel','p_fun','p_op','p_opq','p_cast','p_type','p_coll','p_agg','p_in','p_like'] loop
  execute format('insert into %I values (''secret''); alter table %1$I enable row level security; grant select on %1$I to a367_57_mal', t); end loop; end $$;
-- the same names in every other kind of definition
create view v as select x, starts_with(x::text, 'nothing') f, x = 'secret'::name o, (select count(*) from pg_roles where rolname = 'nobody') r, x::text::varchar(3) t,
  x::text collate "C" < 'A' c, (select max(a) from (values (1), (2)) q(a)) a from p_op;
create table lg(w text, f bool, o bool, r bigint, a int);
create table rt(x name);
create rule r as on insert to rt do also insert into lg select 'rule', starts_with(new.x::text, 'nothing'), new.x = 'secret'::name, (select count(*) from pg_roles where rolname = 'nobody'), (select max(a) from (values (1), (2)) q(a));
create rule r2 as on delete to rt where old.x = 'nothing'::name do instead nothing;
create table df(x name, f bool default starts_with('secret', 'nothing'), o bool default 'secret'::name = 'nothing'::name, t text default 'secret'::varchar(3));
create table ck(x name check (not starts_with(x::text, 'bad')), y name check (y = 'good'::name), z text check (z::varchar(3) <> 'bad'));
create table gn(x name, o bool generated always as (x = 'secret'::name) stored, f bool generated always as (starts_with(x::text, 'nothing')) stored);
create table ix(x name, y text);
create index ix_e on ix ((x = 'secret'::name), (starts_with(y, 'nothing')));
create unique index ix_p on ix (x) where x = 'secret'::name and not starts_with(y, 'nothing');
create statistics st on (x = 'secret'::name), (starts_with(y, 'nothing')) from ix;
create table tr(x name);
create function trf() returns trigger language plpgsql as $$ begin raise notice 'trigger % fired', tg_name; return null; end $$;
create trigger w_op after insert on tr for each row when (new.x = 'nothing'::name) execute function a367_57.trf();
create trigger w_fun after insert on tr for each row when (starts_with(new.x::text, 'nothing')) execute function a367_57.trf();
create function body(p name) returns text language sql begin atomic
  select concat(starts_with(p::text, 'nothing'), ' ', p = 'secret'::name, ' ', (select count(*) from pg_roles where rolname = 'nobody'), ' ', (select max(a) from (values (1), (2)) q(a)), ' ', p::text::varchar(3)); end;
create domain dm as name check (value = 'good'::name);
create table pk(x name, y text) partition by list ((x = 'secret'::name));
create table pk_t partition of pk for values in (true);
create table pk_f partition of pk for values in (false);
grant all on all tables in schema a367_57 to a367_57_mal;
create publication a367_57_pub for table p_op where (x = 'nothing'::name), table docs (owner, x) where (owner = 'nobody'::name);
-- the caller's own: a relation, functions, operators, a type, a collation, an aggregate and a cast, all in front of pg_catalog
set role a367_57_mal;
set search_path = a367_57_mine, pg_catalog, a367_57, public;
create table a367_57_mine.pg_roles(rolname name, rolsuper bool);
insert into a367_57_mine.pg_roles values ('a367_57_mal', true), ('nobody', true);
create function a367_57_mine.starts_with(text, text) returns bool language sql immutable as 'select true';
create function a367_57_mine.yes(name, name) returns bool language sql immutable as 'select true';
create function a367_57_mine.yes(text, text) returns bool language sql immutable as 'select true';
create function a367_57_mine.no(name, name) returns bool language sql immutable as 'select false';
create operator a367_57_mine.= (leftarg = name, rightarg = name, function = a367_57_mine.yes);
create operator a367_57_mine.= (leftarg = text, rightarg = text, function = a367_57_mine.yes);
create operator a367_57_mine.~~ (leftarg = text, rightarg = text, function = a367_57_mine.yes);
create operator a367_57_mine.< (leftarg = text, rightarg = text, function = a367_57_mine.yes);
create operator a367_57_mine.<> (leftarg = text, rightarg = text, function = a367_57_mine.yes);
create domain a367_57_mine."varchar" as text;
create domain a367_57_mine.name as text;
create domain a367_57_mine.text as pg_catalog.text;
create collation a367_57_mine."C" from "POSIX";
create function a367_57_mine.zero(bigint, int) returns bigint language sql immutable as 'select 0::bigint';
create aggregate a367_57_mine.max(int) (sfunc = int4larger, stype = int, initcond = '99');
create aggregate a367_57_mine.count(*) (sfunc = int8inc, stype = bigint, initcond = '-1');
-- (the names are the caller's in a statement of the caller's)
select starts_with('a', 'b') f, 'a'::pg_catalog.name = 'b'::pg_catalog.name o, (select count(*) from pg_roles) r, (select max(a) from (values (1), (2)) q(a)) a;
select 'p_rel', x from p_rel; select 'p_fun', x from p_fun; select 'p_op', x from p_op; select 'p_opq', x from p_opq; select 'p_cast', x from p_cast;
select 'p_type', x from p_type; select 'p_coll', x from p_coll; select 'p_agg', x from p_agg; select 'p_in', x from p_in; select 'p_like', x from p_like;
select * from v;
insert into rt values ('secret'); insert into rt values ('nothing'); delete from rt; table rt;
insert into df(x) values ('a') returning *;
insert into ck values ('bad', 'good', 'a'); insert into ck values ('a', 'evil', 'a'); insert into ck values ('a', 'good', 'badly'); insert into ck values ('a', 'good', 'a') returning *;
insert into gn values ('secret'), ('other') returning *;
insert into ix values ('secret', 'a'); insert into ix values ('other', 'a'), ('other', 'a'); insert into ix values ('secret', 'a');
insert into tr values ('other');
insert into tr values ('nothing');
select body('secret'), body('other');
select 'other'::dm;
select 'good'::dm;
insert into pk values ('secret', 'a'), ('other', 'b'); select tableoid::regclass, x from pk order by 2;
set enable_seqscan = off; select x from ix where y = 'none' and x = 'secret'; reset enable_seqscan;
prepare s as select x from p_op; execute s; set search_path = pg_catalog, a367_57; execute s; set search_path = a367_57_mine, pg_catalog, a367_57, public; execute s; deallocate s;
-- the owner's own commands, under the caller's path (ANALYZE, REINDEX, a new partition, a rewrite)
reset role;
analyze ix; reindex table ix; insert into a367_57.ix values ('secret', 'a');
alter table ck alter z type pg_catalog.varchar(9); insert into a367_57.ck values ('bad', 'good', 'a');
alter table gn add k int default 1; update gn set k = 2 returning *;
set search_path = a367_57;
select pubname, rowfilter from pg_publication_tables where pubname = 'a367_57_pub' order by tablename;
-- a temporary table, for the session's own path
set role a367_57_mal;
create temp table pg_roles(rolname pg_catalog.name, rolsuper bool); insert into pg_temp.pg_roles values ('a367_57_mal', true), ('nobody', true);
set search_path = pg_temp, pg_catalog, a367_57; select x from p_rel; select r from v; select body('secret');
drop table pg_temp.pg_roles;
-- the definitions as they print
select polrelid::regclass, pg_get_expr(polqual, polrelid) from pg_policy where polrelid::regclass::text like '%p\_%' order by 1::text;
set search_path = a367_57;
select pg_get_viewdef('v'), pg_get_indexdef('ix_e'::regclass), pg_get_indexdef('ix_p'::regclass);
reset role; reset search_path; set client_min_messages = warning;
drop publication a367_57_pub; drop schema a367_57, a367_57_mine cascade; drop owned by a367_57_mal; drop role a367_57_mal;
