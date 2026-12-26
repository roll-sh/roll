-- A foreign key's own queries run as the owner of the table they read or change, with the owner's rights (ri_PerformCheck),
-- and so does what the change sets off: triggers, defaults, CHECKs, the events they queue.
create role a369_o1; create role a369_o2; create schema s; grant all on schema s to public;
create function s.who() returns trigger language plpgsql as 'begin raise notice ''% % % user %'', tg_table_name, tg_op, tg_when, current_user; if tg_op = ''DELETE'' then return old; end if; return new; end';
create function s.chk(int) returns boolean language plpgsql as 'begin raise notice ''check user %'', current_user; return true; end';
create function s.def() returns int language plpgsql as 'begin raise notice ''default user %'', current_user; return 0; end';
create table s.pk(a int primary key); create table s.fk(a int default s.def() check (s.chk(a)) references s.pk on delete cascade on update cascade); create table s.fd(a int default s.def() check (s.chk(a)) references s.pk on delete set default); create table s.fr(a int references s.pk);
create trigger t1 before delete or update on s.fk for each row execute function s.who(); create trigger t2 after delete or update on s.fk for each row execute function s.who(); create trigger t3 before delete or update on s.fk for each statement execute function s.who(); create trigger t4 after delete or update on s.fk for each statement execute function s.who();
alter table s.fk owner to a369_o1; alter table s.fd owner to a369_o1; alter table s.fr owner to a369_o1; alter table s.pk owner to a369_o2;
insert into s.pk values (0),(1),(2),(3),(4);
insert into s.fk values (1),(2),(3); insert into s.fd values (3); insert into s.fr values (4);

-- cascades
update s.pk set a = 11 where a = 1;
delete from s.pk where a = 2;
delete from s.pk where a = 3;

-- the childs owner without rights
revoke delete on s.fk from a369_o1; delete from s.pk where a = 11; grant delete on s.fk to a369_o1;
revoke select on s.fk from a369_o1; delete from s.pk where a = 11; grant select on s.fk to a369_o1;
revoke update on s.fk from a369_o1; update s.pk set a = 12 where a = 11; grant update on s.fk to a369_o1;
revoke update on s.fr from a369_o1; delete from s.pk where a = 4; grant update on s.fr to a369_o1;
revoke select on s.fr from a369_o1; delete from s.pk where a = 4; grant select on s.fr to a369_o1; delete from s.pk where a = 4;
revoke update on s.fr from a369_o1; delete from s.pk where a = 0; insert into s.pk values (0); grant update on s.fr to a369_o1;
revoke all on s.fr from a369_o1; insert into s.pk values (77); insert into s.fr values (77); update s.pk set a = 78 where a = 77; update s.pk set a = a where a = 77; delete from s.pk where a = 0; grant all on s.fr to a369_o1;

-- column rights
revoke select on s.fr from a369_o1; grant select (a) on s.fr to a369_o1; delete from s.pk where a = 4; revoke update on s.fr from a369_o1; grant update (a) on s.fr to a369_o1; delete from s.pk where a = 4;
grant all on s.fr to a369_o1;

-- the parents owner without rights
revoke update on s.pk from a369_o2; insert into s.fr values (11); insert into s.fr values (null); update s.fr set a = a; update s.fr set a = 11; grant update on s.pk to a369_o2;
revoke select on s.pk from a369_o2; insert into s.fr values (11); grant select (a) on s.pk to a369_o2; insert into s.fr values (11); grant select on s.pk to a369_o2;

-- schema
create schema h; create table h.pk(a int primary key); create table h.fk(a int references h.pk on delete cascade); alter table h.pk owner to a369_o1; alter table h.fk owner to a369_o1; insert into h.pk values (1), (2); insert into h.fk values (1); delete from h.pk; grant usage on schema h to a369_o1; insert into h.fk values (1); delete from h.pk; 

-- adding a key
create table s.p2(a int primary key); create table s.c2(a int); insert into s.p2 values (1); insert into s.c2 values (1); alter table s.p2 owner to a369_o2; alter table s.c2 owner to a369_o1; revoke all on s.p2 from a369_o2; alter table s.c2 add constraint k1 foreign key (a) references s.p2;
alter table s.c2 drop constraint k1; grant references on s.p2 to a369_o1; set role a369_o1; alter table s.c2 add constraint k1 foreign key (a) references s.p2; reset role; grant select on s.p2 to a369_o1; set role a369_o1; alter table s.c2 add constraint k1 foreign key (a) references s.p2; reset role;
insert into s.c2 values (1); alter table s.c2 drop constraint k1; revoke select on s.p2 from a369_o1; grant select, update on s.p2 to a369_o2; set role a369_o1; alter table s.c2 add constraint k1 foreign key (a) references s.p2; insert into s.c2 values (1); insert into s.c2 values (2); reset role;
truncate s.c2; revoke all on s.p2 from a369_o2; alter table s.c2 drop constraint k1; set role a369_o1; alter table s.c2 add constraint k1 foreign key (a) references s.p2; reset role;

-- partitions
create table s.pp(a int primary key) partition by range(a); create table s.pp1 partition of s.pp for values from (0) to (10); create table s.cc(a int references s.pp on delete cascade) partition by range(a); create table s.cc1 partition of s.cc for values from (0) to (10); alter table s.pp owner to a369_o1; alter table s.pp1 owner to a369_o2; alter table s.cc owner to a369_o1; alter table s.cc1 owner to a369_o2;
insert into s.pp values (1), (2); insert into s.cc values (1), (2); create trigger w before delete on s.cc for each row execute function s.who();
delete from s.pp where a = 1; revoke all on s.cc1 from a369_o2; delete from s.pp where a = 2; revoke all on s.cc from a369_o1; insert into s.pp values (3); delete from s.pp where a = 3; grant all on s.cc to a369_o1; revoke all on s.pp1 from a369_o2; insert into s.pp values (4); insert into s.cc values (4); revoke all on s.pp from a369_o1; insert into s.cc values (4); insert into s.cc1 values (4);

-- rls
create table s.rp(a int primary key); create table s.rc(a int references s.rp on delete cascade); alter table s.rp owner to a369_o1; alter table s.rc owner to a369_o1; alter table s.rp enable row level security; alter table s.rp force row level security; alter table s.rc enable row level security; alter table s.rc force row level security; insert into s.rp values (1); insert into s.rc values (1); set role a369_o1; insert into s.rc values (1); reset role; delete from s.rp; select count(*) from s.rc;

-- nologin owner, view, deferred
create table s.dp(a int primary key); create table s.dc(a int references s.dp deferrable initially deferred); alter table s.dp owner to a369_o2; revoke all on s.dp from a369_o2; begin; insert into s.dc values (1); insert into s.dp values (1); commit;
create view s.v as select * from s.fr; insert into s.v values (11);
begin; set local role a369_o1; insert into s.fk values (11); rollback;
create table s.self(a int primary key, b int references s.self); alter table s.self owner to a369_o1; revoke update on s.self from a369_o1; insert into s.self values (1, 1); insert into s.self values (2, 1); delete from s.self where a = 2;

drop schema s cascade; drop schema h cascade;

-- who the child's triggers are, and their owner's policies
create schema s; grant all on schema s to public; create role a369_u;
create table s.secret(a int); insert into s.secret values (1), (2); alter table s.secret owner to a369_o1; alter table s.secret enable row level security; alter table s.secret force row level security;
create function s.see() returns trigger language plpgsql as 'begin raise notice ''% % sees % as %'', tg_when, tg_level, (select count(*) from s.secret), current_user; begin perform set_config(''role'', ''none'', true); exception when others then raise notice ''%'', sqlerrm; end; begin execute ''set role a369_o2''; exception when others then raise notice ''%'', sqlerrm; end; if tg_op = ''DELETE'' then return old; end if; return new; end';
create function s.seedef() returns bigint language sql security definer as 'select count(*) from s.secret'; alter function s.seedef() owner to a369_o1;
create table s.pk(a int primary key); create table s.fk(a int references s.pk on delete cascade, b int default 5); alter table s.fk owner to a369_o1; grant all on s.pk, s.fk to a369_u; insert into s.pk values (1), (2), (3), (4), (5); insert into s.fk values (1), (2), (3), (4), (5);
create trigger b before delete on s.fk for each row execute function s.see(); create trigger a after delete on s.fk for each row execute function s.see(); create trigger st after delete on s.fk for each statement execute function s.see(); create constraint trigger ct after delete on s.fk deferrable initially deferred for each row execute function s.see();

-- cascade, by postgres, by u
delete from s.pk where a = 1;
set role a369_u; delete from s.pk where a = 2; reset role;

-- the user is the callers again
create function s.boom() returns trigger language plpgsql as 'begin raise exception ''boom as %'', current_user; end'; create trigger z before delete on s.fk for each row execute function s.boom();
insert into s.pk values (7), (5) on conflict do nothing; insert into s.fk values (7);
do $$ begin begin delete from s.pk where a = 7; exception when others then raise notice '% / now %', sqlerrm, current_user; end; raise notice 'then %', current_user; end $$;
delete from s.pk where a = 7; select current_user;
begin; savepoint x; delete from s.pk where a = 7; rollback to x; select current_user; commit;

-- generated check, index expression, domain, view
drop trigger z on s.fk; drop trigger a on s.fk; drop trigger b on s.fk; drop trigger st on s.fk; drop trigger ct on s.fk;
create sequence s.ran_owner; create sequence s.ran_other; grant all on all sequences in schema s to a369_o1;
create function s.who(int) returns int language plpgsql immutable as 'begin perform nextval(case current_user when ''a369_o1'' then ''s.ran_owner'' else ''s.ran_other'' end::regclass); return 1; end';
create function s.ran() returns text language sql as $$ select concat_ws(' ', (select 'owner' from s.ran_owner where is_called), (select 'other' from s.ran_other where is_called)) || left(concat(setval('s.ran_owner', 1, false), setval('s.ran_other', 1, false)), 0) $$;
create table s.g(a int references s.pk on update cascade on delete set default, d int default s.who(1), c int generated always as (s.who(a)) stored, constraint k check (s.who(a) = 1)); alter table s.g owner to a369_o1;
delete from s.fk; insert into s.g(a) values (7); select s.ran();

-- update cascade
update s.pk set a = 8 where a = 7; select s.ran();

-- set default (null)
delete from s.pk where a = 8; select s.ran();

-- deferred key at commit
create table s.p3(a int primary key); create table s.c3(a int references s.p3 deferrable initially deferred); alter table s.p3 owner to a369_o2; alter table s.c3 owner to a369_o1; revoke select on s.p3 from a369_o2;
begin; insert into s.c3 values (1); insert into s.p3 values (1); set constraints all immediate; rollback;
begin; insert into s.c3 values (1); insert into s.p3 values (1); commit; select count(*) from s.c3;

-- period
create extension if not exists btree_gist; create table s.pp(id int, v int4range, primary key (id, v without overlaps)); create table s.cp(id int, v int4range, foreign key (id, period v) references s.pp); alter table s.pp owner to a369_o2; alter table s.cp owner to a369_o1;
insert into s.pp values (1, '[1,10)'); insert into s.cp values (1, '[2,5)'); revoke update on s.pp from a369_o2; insert into s.cp values (1, '[3,5)'); grant update on s.pp to a369_o2; delete from s.pp; grant select, update on s.pp to a369_o1; delete from s.pp; revoke update on s.pp from a369_o1; delete from s.pp; revoke all on s.cp from a369_o1; delete from s.pp;

-- a deferred constraint's recheck, by the role that wrote the row (`wu` notes who in sequences)
create sequence s.as_u; create sequence s.as_other; grant all on all sequences in schema s to a369_u; create table s.dq(a int, u int);
create function s.wu(int) returns int language plpgsql immutable as 'begin perform nextval(case current_user when ''a369_u'' then ''s.as_u'' else ''s.as_other'' end::regclass); return $1; end';
alter table s.dq add constraint dx exclude (s.wu(a) with =) deferrable initially deferred; grant all on s.dq to a369_u;
begin; set local role a369_u; insert into s.dq values (2, 2); insert into s.dq values (2, 3); delete from s.dq where u = 3; insert into s.dq values (3, 4); insert into s.dq values (3, 5); reset role; select setval('s.as_u', 1, false), setval('s.as_other', 1, false); commit;
select (select is_called from s.as_u) as as_u, (select is_called from s.as_other) as as_other;

drop schema s cascade; drop extension btree_gist; drop role a369_o1; drop role a369_o2; drop role a369_u;

-- rights taken away in the middle of a statement: the rows after it are refused
create role a369_o1; create role a369_o2; create schema s; grant all on schema s to a369_o1, a369_o2; create table s.mp(a int primary key); insert into s.mp select generate_series(1, 9); create table s.mc(a int, n int references s.mp, m int references s.mp on delete cascade); alter table s.mp owner to a369_o2; alter table s.mc owner to a369_o1; grant select on s.mp, s.mc to a369_o1;
create function s.rv() returns trigger language plpgsql as $$ begin if new.a = 2 then revoke select on s.mp from a369_o2; end if; return null; end $$; create trigger "A" after insert on s.mc for each row execute function s.rv();
insert into s.mc values (1, 1, 1), (3, 3, 3); insert into s.mc values (1, 4, 4), (2, 5, 5), (3, 6, 6); select count(*) from s.mc;
create function s.rd() returns trigger language plpgsql as $$ begin if old.a = 1 then revoke delete on s.mc from a369_o1; end if; return old; end $$; update s.mc set n = null; create trigger b before delete on s.mc for each row execute function s.rd();
delete from s.mp where a in (1, 3); select count(*) from s.mc; delete from s.mp where a = 3; delete from s.mp where a = 1; select count(*) from s.mc;
drop schema s cascade; drop role a369_o1; drop role a369_o2;

-- what a name finds in what a cascade runs: by the owner's search_path (their "$user", no schema they may not use)
create role a369_o1; create role a369_o2; create schema a369_o1 authorization a369_o1; create schema s; grant all on schema s to a369_o1, a369_o2; create schema hid; 
create table public.me(t text); insert into public.me values ('public'); grant select on public.me to public; create table a369_o1.me(t text); insert into a369_o1.me values ('owner''s'); grant select on a369_o1.me to public; create table hid.me(t text); insert into hid.me values ('hidden'); grant select on hid.me to public;
create function public.fme() returns text language sql as 'select ''public''::text'; create function a369_o1.fme() returns text language sql as 'select ''owner''''s''::text'; alter function a369_o1.fme() owner to a369_o1;
create function s.sq() returns text language sql as 'select t from me limit 1'; create function s.inl() returns text language sql stable as 'select t from me';
create function s.tg() returns trigger language plpgsql as $$ begin raise notice '% %: % % % % %', tg_when, tg_table_name, (select t from me), fme(), s.sq(), s.inl(), current_schemas(false); return old; end $$;
create function s.dflt() returns int language plpgsql as $$ begin raise notice 'default: % %', (select t from me), fme(); return null; end $$;
create table s.pk(a int primary key); insert into s.pk values (1), (2), (3), (4), (5), (6); create table s.fk(a int references s.pk on delete cascade); insert into s.fk values (1), (2), (3), (4), (5), (6); create table s.fd(a int default s.dflt() references s.pk on delete set default); insert into s.fd values (3), (5);
create trigger b before delete on s.fk for each row execute function s.tg(); create trigger a after delete on s.fk for each row execute function s.tg(); create constraint trigger c after delete on s.fk deferrable initially deferred for each row execute function s.tg();
alter table s.fk owner to a369_o1; alter table s.fd owner to a369_o1;

-- by the superuser
delete from s.pk where a = 1;

-- deleted directly, then by the cascade
delete from s.fk where a = 2; delete from s.pk where a = 2; delete from s.pk where a = 3;

-- a schema the owner may not use
set search_path = hid, "$user", public; delete from s.pk where a = 4; delete from s.fk where a = 5; delete from s.pk where a = 5; reset search_path;
drop schema s cascade; drop schema hid cascade; drop schema a369_o1 cascade; drop table public.me; drop function public.fme(); drop role a369_o1; drop role a369_o2;
