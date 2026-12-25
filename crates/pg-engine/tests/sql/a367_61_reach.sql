-- What a statement has in reach by name (its WITH items, a trigger function's transition tables, variables and
-- arguments) is its own: no policy, view, rule, function or table's expression it uses finds its relations there.
create role a367_61_mal login;
create schema a367_61 authorization a367_61_mal;
set search_path = a367_61, public;
create table docs(owner name, x text);
insert into docs values ('postgres', 'secret'), ('a367_61_mal', 'mine');
alter table docs enable row level security;
create policy p on docs using (exists (select from pg_roles where rolname = current_user and rolsuper) or owner = current_user)
  with check (exists (select from pg_roles where rolname = current_user and rolsuper) or owner = current_user);
create table members(who name, tenant int);
insert into members values ('postgres', 1);
create table inv(tenant int, x text);
insert into inv values (1, 'invoice of tenant 1');
alter table inv enable row level security;
create policy t on inv using (tenant in (select tenant from members where who = current_user));
create table two(x text);
create policy w on two using (exists (with pg_roles(rolname, n) as (select r.rolname, 1 from pg_roles r where r.rolname = current_user)
  select from pg_roles a group by a.rolname
    having 1 = (with pg_roles(m) as (select n + 1 from pg_roles) select max(a.n) from pg_roles where m = 2)
      and exists (with deep(k) as (select n from pg_roles) select from deep, pg_catalog.pg_roles b where k = 1 and b.rolname = a.rolname and (b.rolsuper or x = 'mine'))));
insert into two values ('of the superuser'), ('mine');
alter table two enable row level security;
create view vr as select count(*) n from pg_roles where rolname = 'nobody';
create view sbv with (security_barrier) as select * from docs where owner in (select rolname from pg_roles where rolname in ('a367_61_mal', 'nobody'));
create view siv with (security_invoker) as select * from docs;
create materialized view mv as select count(*) n from pg_roles where rolname = 'nobody';
create function sdf() returns bigint language sql security definer begin atomic select count(*) from pg_roles where rolname = 'nobody'; end;
create function sds() returns bigint language sql security definer as 'select count(*) from pg_roles where rolname = ''nobody''';
create function inl() returns bigint language sql stable as 'select count(*) from pg_roles where rolname = ''nobody''';
create function srf() returns setof name language sql stable as 'select rolname from pg_roles where rolname = ''nobody''';
create function dpl() returns bigint language plpgsql security definer as 'begin return (select count(*) from pg_roles where rolname = ''nobody''); end';
create function dex() returns bigint language plpgsql security definer as 'declare n bigint; begin execute ''select count(*) from pg_roles where rolname = ''''nobody'''''' into n; return n; end';
create function argd(a bigint default dpl()) returns bigint language sql as 'select a';
create table rt(a int);
create table lg(n bigint, w text);
create rule r as on insert to rt do also insert into lg select count(*), 'rule' from pg_roles where rolname = 'nobody';
create rule r2 as on update to rt where exists (select from pg_roles where rolname = 'nobody') do instead nothing;
insert into rt values (1);
create view iv as select 1 as a;
create function ivf() returns trigger language plpgsql security definer as $$ begin insert into lg select count(*), 'instead of' from pg_roles where rolname = 'nobody'; return new; end $$;
create trigger iot instead of insert on iv for each row execute function ivf();
create domain dom as int check (value > 0 and dpl() = 0);
create table tt(a int, b bigint default dpl(), c bigint check (sds() = 0), d dom default 1);
create function imm(int) returns bigint language plpgsql immutable as 'begin return (select count(*) from pg_roles where rolname = ''nobody''); end';
create table gen(a int, g bigint generated always as (imm(a)) stored);
create table ix(a int);
create index on ix (imm(a)) where imm(a) = 0;
create function wf() returns trigger language plpgsql security definer as $$ begin insert into lg select count(*), tg_name from pg_roles where rolname = 'nobody'; return null; end $$;
create table wh(a int);
create trigger wh_when after insert on wh for each row when (dpl() = 0) execute function wf();
create table pk(a int primary key);
create table fk(a int references pk on delete cascade);
insert into pk values (1);
insert into fk values (1);
create procedure pr(inout n bigint) language plpgsql as $$ begin n := (select count(*) from pg_roles where rolname = 'nobody'); end $$;
create table allowed(owner name, x text);
create table own(owner name, x text);
alter table own enable row level security;
create policy s on own for select using (exists (select from allowed a where a.owner = current_user));
create policy i on own for insert with check (true);
insert into own values ('postgres', 'secret row');
create function evf() returns event_trigger language plpgsql as $$ begin
  raise notice 'event trigger: %', (select count(*) from pg_roles where rolname = 'nobody'); end $$;
create event trigger a367_61_ev on ddl_command_end when tag in ('CREATE SEQUENCE') execute function evf();
grant trigger on own to a367_61_mal;
grant select, insert, update, delete on all tables in schema a367_61 to a367_61_mal;

set role a367_61_mal;
-- WITH items
select x from docs;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true), ('nobody', true)) select x from docs;
with pg_roles(rolname, rolsuper) as materialized (values ('a367_61_mal'::name, true), ('nobody', true))
  select x, (select n from vr), (select n from mv), sdf(), sds(), inl(), dpl(), dex(), argd(), (select count(*) from srf()) srf from docs;
with recursive pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from docs;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true), ('nobody', true)) select x from (select x from sbv) q;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from siv;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from members right join lateral (select x from docs) d on true;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)), d as (select x from docs) select x from d;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) insert into docs values ('postgres', 'forged');
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) insert into siv values ('postgres', 'forged');
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) update docs set x = x || '!' returning x;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) update docs set owner = 'postgres';
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) delete from docs where owner = 'postgres' returning x;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true))
  merge into docs using (select 1) s on true when matched then update set x = x || '?' returning x;
with members(who, tenant) as (values ('a367_61_mal'::name, 1)) select * from inv;
with docs(owner, x) as (values ('nobody'::name, 'of the WITH item')) select x from docs;
with docs(owner, x) as (values ('nobody'::name, 'of the WITH item')) select x from siv;
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) insert into rt values (5);
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) update rt set a = 6 where a = 5;
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) insert into iv values (5);
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) insert into tt(a) values (1) returning b, d;
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) insert into gen(a) values (1) returning g;
with pg_roles(rolname, rolsuper) as (values ('nobody'::name, true)) insert into wh values (1);
with pk(a) as (values (2)) insert into fk values (2);
with fk(a) as (values (0)) delete from pk where a = 1;
select count(*) from fk;
insert into pk values (1);
insert into fk values (1);
with allowed(owner, x) as (values ('a367_61_mal'::name, '')) select x from own;
select x from two;
with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)), deep(k) as (values (1)) select x from two;
with a as (with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)), deep(k) as (values (1))
  select (with b as (select x from two) select max(b.x) from b) y, count(*) from pg_roles) select * from a;
prepare s as with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from docs;
execute s;
select x from docs;
begin;
declare c cursor for with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from docs;
fetch all from c;
commit;
copy (with pg_roles(rolname, rolsuper) as (values ('a367_61_mal'::name, true)) select x from docs) to stdout;

-- variables and arguments
do $$ #variable_conflict use_variable
  declare rolname name := 'a367_61_mal'; rolsuper bool := true; owner name := 'a367_61_mal'; who name := 'a367_61_mal'; r record;
  begin
    for r in select d.x from docs d loop raise notice 'variables: %', r.x; end loop;
    raise notice '% % % %', (select count(*) from inv), sdf(), inl(), (select n from vr);
  end $$;
create function va(rolname name, rolsuper bool, owner name) returns setof text language sql as 'select d.x from docs d';
select va('a367_61_mal', true, 'a367_61_mal');

-- transition tables
create table mine(rolname name, rolsuper bool);
create table inner_t(a int);
create function inv_pl() returns bigint language plpgsql as 'begin return (select count(*) from pg_roles where rolname = ''nobody''); end';
create function inner_f() returns trigger language plpgsql as $$ begin
  raise notice 'nested: %', (select count(*) from pg_roles where rolname = 'nobody'); return null; end $$;
create trigger it after insert on inner_t for each statement execute function inner_f();
create function seen() returns mine language plpgsql as $$ begin raise notice 'in return: %', inv_pl(); return null; end $$;
create function tf() returns trigger language plpgsql as $$
declare n bigint; r record; c cursor for select count(*) from pg_roles where rolname = 'nobody'; rc refcursor;
begin
  for r in select x from docs loop raise notice 'policy: %', r.x; end loop;
  for r in execute 'select x from docs' loop raise notice 'policy, execute: %', r.x; end loop;
  raise notice 'view % matview % definer % % % % inline % set % default % invoker %', (select v.n from vr v), (select v.n from mv v), sdf(), sds(), dpl(), dex(), inl(), (select count(*) from srf()), argd(), inv_pl();
  insert into rt values (7);
  update rt set a = 8 where a = 7;
  insert into iv values (7);
  insert into tt(a) values (7) returning b into n;
  raise notice 'default %', n;
  insert into gen(a) values (7) returning g into n;
  raise notice 'generated %', n;
  insert into ix values (7);
  insert into wh values (7);
  insert into inner_t values (7);
  insert into fk values (1);
  create sequence sq;
  call pr(n);
  raise notice 'procedure %', n;
  do $d$ begin raise notice 'do %', (select count(*) from pg_roles where rolname = 'nobody'); end $d$;
  begin
    insert into docs values ('postgres', 'forged');
  exception when insufficient_privilege then
    raise notice 'refused; own, in the handler: %', (select count(*) from pg_roles where rolname = 'nobody');
  end;
  -- its own statements, all of them
  select count(*) into n from pg_roles where rolname = 'nobody';
  raise notice 'own %', n;
  execute 'select count(*) from pg_roles where rolname = ''nobody''' into n;
  raise notice 'own, execute %', n;
  open c; fetch c into n; close c;
  raise notice 'own, cursor %', n;
  open rc for execute 'select count(*) from pg_roles where rolname = ''nobody'''; fetch rc into n; close rc;
  raise notice 'own, cursor of execute %', n;
  for r in execute 'explain (costs off) select * from pg_roles' loop raise notice 'own, explain %', r; end loop;
  update rt set a = a where exists (select from pg_roles where rolname = 'nobody');
  get diagnostics n = row_count;
  raise notice 'own, in an update %', n > 0;
  raise notice 'qualified %', (select count(*) from pg_catalog.pg_roles where rolname = 'nobody');
  return seen();
end $$;
create trigger t after insert on mine referencing new table as pg_roles for each statement execute function tf();
insert into mine values ('a367_61_mal', true), ('nobody', true);
drop trigger t on mine;
-- a policy on the trigger's own table, foreign keys
create function ownf() returns trigger language plpgsql as $$ begin
  raise notice 'own table: % of %', (select count(*) from own), (select count(*) from allowed); return null; end $$;
create trigger t after insert on own referencing new table as allowed for each statement execute function ownf();
insert into own values ('a367_61_mal', 'x');
create table keys(a int);
create function kf() returns trigger language plpgsql as $$ begin insert into fk select a from pk; return null; end $$;
create trigger t after insert on keys referencing new table as pk for each statement execute function kf();
insert into keys values (3);
create function kf2() returns trigger language plpgsql as $$ begin delete from pk where a = 1; raise notice 'of the transition table: %', (select count(*) from fk); return null; end $$;
create trigger t2 after delete on keys referencing old table as fk for each statement execute function kf2();
delete from keys;
select count(*) from fk;
-- made in a trigger function: what is stored doesn't name them, what runs at once may
create function mk() returns trigger language plpgsql as $$ begin
  begin create view made_v as select * from pg_roles; raise notice 'view %', (select count(*) from made_v where rolname = 'nobody'); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create materialized view made_m as select * from pg_roles; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create table made_t as select rolname from pg_roles; raise notice 'table %', (select count(*) from made_t); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin execute 'declare made_c cursor for select count(*) from pg_roles'; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  return null; end $$;
create trigger t after insert on mine referencing new table as pg_roles for each statement execute function mk();
insert into mine values ('nobody', true);
drop trigger t on mine;
drop view made_v;
drop table made_t;
create function mk2() returns trigger language plpgsql as $$ begin
  begin create view made_v as select * from newrows; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create materialized view made_m as select * from newrows; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin insert into newrows values ('x'); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin execute 'declare made_c cursor for select count(*) from newrows'; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create function made_f() returns bigint language sql as 'select count(*) from newrows'; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create function made_f() returns bigint language sql begin atomic select count(*) from newrows; end; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create policy made_p on mine using (exists (select from newrows)); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin create rule made_r as on delete to mine do also select count(*) from newrows; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin perform query_to_xml('select count(*) from newrows', false, false, ''); exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  return null; end $$;
create trigger t after insert on mine referencing new table as newrows for each statement execute function mk2();
insert into mine values ('nobody', true);
drop trigger t on mine;
-- the name is gone with the function (18.6 frees the rows under a cursor it left open: not read here)
create function lc() returns trigger language plpgsql as $$ declare k refcursor := 'kept'; begin open k for select rolname from pg_roles; return null; end $$;
create trigger t after insert on mine referencing new table as pg_roles for each statement execute function lc();
begin;
insert into mine values ('row of the statement', true);
select count(*) from pg_roles where rolname = 'row of the statement';
commit;
drop trigger t on mine;
-- the same function's kept plans, with the name taken and not, in both orders
create function kept_plans() returns trigger language plpgsql as $$ begin raise notice '% sees %, called %', tg_name, (select count(*) from pg_roles where rolname = 'nobody'), inv_pl(); return null; end $$;
create trigger t_with after insert on mine referencing new table as pg_roles for each statement execute function kept_plans();
create trigger t_without after insert on mine for each statement execute function kept_plans();
insert into mine values ('nobody', true);
insert into mine values ('nobody', true), ('nobody', false);
select inv_pl();
alter trigger t_with on mine rename to z_with;
insert into mine values ('nobody', true);
reset role;
with pg_roles(rolname, rolsuper) as (values ('x'::name, false)), deep(k) as (values (0)) select x from two;
select w, n, count(*) from lg group by 1, 2 order by 1, 2;
select owner, x from docs order by 1, 2;
select count(*) from ix where imm(a) = 0;
set client_min_messages = warning;
drop event trigger a367_61_ev;
drop schema a367_61 cascade;
drop role a367_61_mal;
