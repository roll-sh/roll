-- What runs inside a DDL statement (a function its CHECK, default, index or query calls) meets everyone else's
-- definitions as they were stored, whatever text the statement has itself: the same as theirs, or one theirs is part of.
create role ali56d login;
create role mal56d login;
create schema app56d authorization ali56d;
create schema mal56d authorization mal56d;
grant usage on schema app56d to mal56d;
set role ali56d;
set search_path = app56d;
create table acc(id int, owner varchar(20), secret text);
insert into acc values (1, 'alice', 'a'), (2, 'bob', 'b'), (3, 'MAL56D', 'm');
create policy p on acc using (lower(owner) = current_user);
alter table acc enable row level security;
grant select on acc to mal56d;
create view vb with (security_barrier) as select id, secret from acc where lower(owner) = 'mal56d';
grant select on vb to mal56d;
create table ck(o varchar(20) check (lower(o) <> 'bad'));
grant insert, select on ck to mal56d;
create table ex(v varchar(20), exclude using btree (lower(v) with =) where (lower(v) <> 'free'));
insert into ex values ('a');
grant insert, select on ex to mal56d;
create function sd(x varchar) returns text language sql security definer begin atomic select lower(x); end;
create function sdr(x varchar) returns text language sql security definer return lower(x);
create function sdt(x varchar) returns text language sql security definer begin atomic select 'one'; select lower(x); end;
reset role;
set role mal56d;
set search_path = mal56d;
create function lower(varchar) returns text language sql stable as $$ select current_user::text $$;
create function lower(text) returns text language sql stable as $$ select current_user::text $$;
create function peek(int) returns int language plpgsql volatile as $$
declare a text; v text; begin
  select string_agg(secret, ',' order by id) into a from app56d.acc;
  execute 'select string_agg(secret, '','' order by id) from app56d.vb' into v;
  raise notice 'acc %, vb %, sd % % %', a, v, app56d.sd('Q'), app56d.sdr('Q'), app56d.sdt('Q');
  begin insert into app56d.ck values ('BAD'); raise notice 'bad row in'; exception when check_violation then raise notice 'check held'; end;
  return 1;
end $$;
create function peeki(int) returns int language plpgsql immutable as $$
declare a text; v text; begin
  execute 'select string_agg(secret, '','' order by id) from app56d.acc' into a;
  select string_agg(secret, ',' order by id) into v from app56d.vb;
  raise notice 'acc %, vb %, sd % % %', a, v, app56d.sd('Q'), app56d.sdr('Q'), app56d.sdt('Q');
  return 1;
end $$;
select peek(1);
insert into app56d.ex values ('A');
insert into app56d.ex values ('FREE'), ('free'), ('b');
create table t(id int, owner varchar(20), o varchar(20));
insert into t values (1, 'mal56d', 'y');
-- ADD CHECK: the same texts, and texts they are part of.
alter table t add constraint c1 check (lower(owner) = current_user), add constraint c2 check (lower(o) <> 'bad'),
  add constraint c3 check (lower(owner) = 'mal56d'), add constraint c4 check (peek(id) = 1);
alter table t add constraint d1 check (id > 0 and lower(owner) = current_user or lower(o) <> 'bad'), add constraint d2 check (peek(id) = 1);
-- VALIDATE.
alter table t drop constraint c4, drop constraint d2;
alter table t add constraint v1 check (peek(id) = 1) not valid;
alter table t add constraint v2 check (lower(owner) = current_user and lower(o) <> 'bad') not valid, validate constraint v1, validate constraint v2;
alter table t drop constraint v1;
-- A new column's default, ALTER TYPE ... USING, a stored generation expression.
alter table t add column q int default peek(2), add constraint e1 check (lower(owner) = current_user), add constraint e2 check (lower(o) <> 'bad');
alter table t alter column q type bigint using peek(3), add constraint e3 check (lower(owner) = current_user), add constraint e4 check (lower(o) <> 'bad');
alter table t add column g int generated always as (peeki(id)) stored, add constraint e5 check (lower(owner) = current_user);
-- An index on an expression, and its predicate.
create function low(varchar) returns text language sql immutable as $$ select 'x' $$;
create index t_ix on t ((lower(owner) = current_user), peeki(id));
create index t_ix on t (peeki(id)) where peeki(id) = 1;
reindex index t_ix;
drop index t_ix;
-- CREATE TABLE AS, materialized views.
create table ct as select peek(1), lower(x.o) = current_user as same, lower(o) <> 'bad' as ok, (select lower(x) from (select 'Q'::varchar x) q) l,
  app56d.sd('Q'), app56d.sdr('Q'), app56d.sdt('Q') from t x;
select * from ct;
create materialized view mv as select v.*, peek(1), lower(owner) = current_user as same, lower(o) <> 'bad' as ok, (select lower(x) from (select 'Q'::varchar x) q) l,
  app56d.sd('Q'), app56d.sdr('Q'), app56d.sdt('Q') from t, app56d.vb v;
select * from mv;
refresh materialized view mv;
select * from mv;
create view v as select peek(1), lower(owner) = current_user as same, (select lower(x) from (select 'Q'::varchar x) q) l, app56d.sd('Q') from t;
select * from v;
-- ATTACH PARTITION, CREATE TABLE ... PARTITION OF. (Told once: how often a key is computed isn't what this is about.)
create function peek1(int) returns int language plpgsql immutable as $$ begin
  if current_setting('mal56d.told', true) is distinct from 'yes' then perform set_config('mal56d.told', 'yes', false), mal56d.peeki(1); end if;
  return 1;
end $$;
create table pt(id int, owner varchar(20), o varchar(20)) partition by list (peek1(id));
create table p1(id int, owner varchar(20), o varchar(20), check (lower(owner) = current_user), check (lower(o) <> 'bad'));
insert into p1 values (1, 'mal56d', 'y');
alter table pt attach partition p1 for values in (1);
create table p2 partition of pt (check (lower(owner) = current_user)) default;
-- A trigger's WHEN, and what its function meets.
create function trg() returns trigger language plpgsql as $$ begin perform peek(1); return new; end $$;
create trigger tr before insert on t for each row when (lower(new.owner) = current_user and lower(new.o) <> 'bad') execute function trg();
insert into t(id, owner, o) values (2, 'z', 'z');
-- CREATE TABLE's own defaults; a domain's CHECK over stored values.
create table d2(a int default peek(1), o varchar default 'x', check (lower(o) <> 'bad'), check (peek(1) = 1));
insert into d2 default values;
create domain dom as varchar;
create table dt(d dom);
insert into dt values ('k');
create function peekt(varchar) returns bool language sql as 'select mal56d.peek(1) = 1';
alter domain dom add constraint k1 check (lower(value) <> 'bad' and peekt(value));
-- Extended statistics, a policy, a rule.
select set_config('mal56d.told', 'no', false);
create statistics st on (lower(owner) = current_user), (peek1(id)) from t;
analyze t;
create policy tp on t using (lower(owner) = current_user and peek(id) = 1);
create rule r as on update to d2 where lower(old.o) <> 'bad' do also select peek(1);
update d2 set a = 2;
-- DDL in a function and in a DO block.
do $$ begin
  alter table mal56d.t add constraint do1 check (lower(owner) = current_user), add constraint do2 check (lower(o) <> 'bad'), add constraint do3 check (peek(id) = 1);
  create table mal56d.dd as select peek(1) as p, lower(owner) = current_user as same from mal56d.t;
end $$;
create function ddlf() returns int language plpgsql as $$ begin
  create temp table tt56 as select peek(1) as p, lower(owner) = current_user as same from mal56d.t;
  return (select count(*) from app56d.acc);
end $$;
create table nested as select ddlf(), lower(owner) = current_user as same from t limit 1;
select * from nested;
-- Nothing got through, and plans kept from inside those statements are no exception.
table app56d.ck;
select peek(1), peeki(1);
select pg_get_functiondef('app56d.sd'::regproc), pg_get_function_sqlbody('app56d.sdr'::regproc);
select pg_get_viewdef('app56d.vb'), (select ev_action like '%:funcid 870 %' from pg_rewrite where ev_class = 'app56d.vb'::regclass) builtin,
  (select prosqlbody like '%:funcid 870 %' from pg_proc where oid = 'app56d.sd'::regproc) builtin;
create table ex2 as select 1 as x, lower(v) <> 'free' as same, lower(v) as l from app56d.ex;
insert into app56d.ex values ('B');
alter domain dom drop constraint k1;
reset role;
drop owned by mal56d, ali56d cascade;
drop role mal56d, ali56d;
