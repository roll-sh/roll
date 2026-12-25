-- Whatever runs a table's own functions by itself runs them as the table's owner, with a safe search_path, whoever
-- gave the command (a superuser here). `w` notes who it ran as in sequences, which no rollback or restriction undoes.
create role a369_own; create role a369_def;
create schema m; grant all on schema m to a369_own, a369_def;
create sequence m.owner; create sequence m.caller; create sequence m.definer; create sequence m.safe; create sequence m.unsafe; create sequence m.role_kept; create sequence m.role_set;
grant all on all sequences in schema m to a369_own, a369_def;
create function m.note() returns void language plpgsql as $$ begin
  perform nextval(case current_user when 'a369_own' then 'm.owner' when 'a369_def' then 'm.definer' else 'm.caller' end::regclass);
  perform nextval(case when current_setting('search_path') = 'pg_catalog, pg_temp' then 'm.safe' else 'm.unsafe' end::regclass);
  begin perform set_config('role', 'none', false); perform nextval('m.role_set'); exception when others then perform nextval('m.role_kept'); end;
end $$;
create function m.w(int) returns int language plpgsql immutable as $$ begin perform m.note(); return $1; end $$;
create function m.told() returns text language plpgsql as $$ declare s text; o text := ''; b bool; begin
  foreach s in array array['owner', 'definer', 'caller', 'safe', 'unsafe', 'role_kept', 'role_set'] loop
    execute 'select is_called from m.' || s into b; if b then o := o || ' ' || s; perform setval(('m.' || s)::regclass, 1, false); end if;
  end loop; return ltrim(o); end $$;

create table m.t(a int, b int); insert into m.t select g, g from generate_series(1, 20) g;
create table m.x(a int, b int); insert into m.x select g, g from generate_series(1, 20) g;
create table m.s(a int, b int); insert into m.s select g, g from generate_series(1, 20) g;
alter table m.t owner to a369_own; alter table m.x owner to a369_own; alter table m.s owner to a369_own;

-- an index
create index ti on m.t(m.w(a)); select m.told();
create index tp on m.t(b) where m.w(a) > 0; select m.told();
reindex index m.ti; select m.told();
reindex table m.t; select m.told();
analyze m.t; select m.told();
vacuum full m.t; select m.told();
cluster m.t using ti; select m.told();
alter table m.t alter b type bigint; select m.told();
truncate m.t; select m.told();
insert into m.t values (1, 1); select m.told();

-- an exclusion constraint
alter table m.x add constraint xe exclude (m.w(a) with =); select m.told();
insert into m.x values (30, 30); select m.told();
reindex table m.x; select m.told();
analyze m.x; select m.told();
vacuum full m.x; select m.told();
alter table m.x cluster on xe;
alter table m.x alter b type bigint; select m.told();
alter table m.x alter a type int using a + 1; select m.told();

-- statistics on an expression
create statistics m.st on (m.w(a)), b from m.s; select m.told();
analyze m.s; select m.told();
vacuum analyze m.s; select m.told();
create table m.s1() inherits (m.s); insert into m.s1 values (101, 1); alter table m.s1 owner to a369_own; analyze m.s; select m.told();

-- a materialized view
create materialized view m.v as select m.w(a) as a from m.s with no data; alter materialized view m.v owner to a369_own; select m.told();
refresh materialized view m.v; select m.told();
create unique index on m.v(a); refresh materialized view concurrently m.v; select m.told();

-- a SECURITY DEFINER function in between, and an error the function catches: the owner again after each
create function m.d(int) returns int language plpgsql security definer set search_path = m as $$ begin perform note(); return $1; end $$; alter function m.d(int) owner to a369_def;
create function m.dq(int) returns int language sql security definer immutable as 'select m.w($1)'; alter function m.dq(int) owner to a369_def;
create function m.w2(int) returns int language plpgsql immutable as $$ begin perform m.d($1); return $1; end $$;
create function m.w3(int) returns int language plpgsql immutable as $$ begin begin perform m.d(1 / 0); exception when division_by_zero then null; end; perform m.note(); return $1; end $$;
create table m.f(a int, b int); insert into m.f select g, g from generate_series(1, 20) g; alter table m.f owner to a369_own;
create statistics m.f1 on (m.w2(a)) from m.f; analyze m.f; select m.told(); drop statistics m.f1;
create statistics m.f2 on (m.dq(a)) from m.f; analyze m.f; select m.told(); drop statistics m.f2;
create statistics m.f3 on (m.w3(a)) from m.f; analyze m.f; select m.told(); drop statistics m.f3;
create index f4 on m.f(m.w2(a)); select m.told(); vacuum full m.f; select m.told(); reindex table m.f; select m.told(); drop index m.f4;
create index f5 on m.f(m.dq(a)); select m.told(); analyze m.f; select m.told();
create view m.fv as select m.dq(a) as a, m.w(b) as b from m.f; select count(a), count(b) from m.fv; select m.told();
create materialized view m.fm as select m.dq(a) as a, m.w2(b) as b from m.f with no data; alter materialized view m.fm owner to a369_own; refresh materialized view m.fm; select m.told();

-- what is computed when it is first needed, by whichever statement that is (told: only what shouldn't be)
create function m.wrong() returns text language plpgsql as $$ declare s text := m.told(); begin return coalesce((select string_agg(x, ' ') from unnest(string_to_array(s, ' ')) x where x in ('caller', 'unsafe', 'role_set')), 'nothing'); end $$;
create table m.k(a int, b int); insert into m.k select g, g from generate_series(1, 20) g; alter table m.k owner to a369_own;
create index k1 on m.k((a + m.w(1))); select m.wrong(); analyze m.k; select m.wrong(); vacuum m.k; select m.wrong(); vacuum full m.k; select m.wrong(); reindex index m.k1; select m.wrong(); cluster m.k using k1; select m.wrong();
create statistics m.k2 on (b + m.w(1)) from m.k; select m.told() is not null; drop index m.k1; analyze m.k; select m.wrong();
create materialized view m.km as select a from m.k; alter materialized view m.km owner to a369_own; create index k3 on m.km((a + m.w(1))); select m.told() is not null; refresh materialized view m.km; select m.wrong();
create function m.wa(int) returns int[] language plpgsql immutable as $$ begin perform m.note(); return array[$1]; end $$;
create table m.g(a int, l int[], p point); insert into m.g select g, array[g, g + 1], point(g, g) from generate_series(1, 50) g; alter table m.g owner to a369_own;
create index g1 on m.g using gin (l, m.wa(a)); create index g2 on m.g using gist (p) where m.w(a) > 0; create index g3 on m.g using hash (m.w(a)); select m.wrong();
set enable_seqscan = off; select count(*) from m.g where l @> array[3]; select m.wrong(); select count(*) from m.g where p <@ box '((0,0),(9,9))'; select m.wrong(); reset enable_seqscan;
select pg_relation_size('m.g1') > 0, pg_relation_size('m.g2') > 0, pg_relation_size('m.g3') > 0; select m.wrong();
vacuum m.g; select m.wrong(); vacuum full m.g; select m.wrong(); analyze m.g; select m.wrong();

-- the user, search_path and role are the caller's again, after an error too
create function m.no(int) returns int language plpgsql immutable as $$ begin if $1 > 10 then raise exception 'no % as %', $1, current_user; end if; return $1; end $$;
create index on m.s(m.no(a));
select current_user, current_setting('search_path');
drop statistics m.st; create statistics m.sn on (m.no(a)) from m.s;
analyze m.s;
select current_user, current_setting('search_path');
begin; savepoint p; analyze m.s; rollback to p; select current_user, current_setting('search_path'), current_setting('role'); insert into m.t values (2, 2); commit; select m.told();
begin; savepoint p; reindex table m.s; savepoint q; set local search_path = m; analyze s; rollback to q; select current_user, current_setting('search_path'); commit;
do $$ begin analyze m.s; exception when others then raise notice '% / %', sqlerrm, current_user; end $$;
select current_user, current_setting('search_path');

drop schema m cascade;
drop role a369_own; drop role a369_def;
