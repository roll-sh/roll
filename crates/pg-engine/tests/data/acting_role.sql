# Who a session may act as (role, session_authorization) and what only superusers may set, by every way in, from logins
# that may not: \db starts a cluster-wide clean slate, \login <user> [startup parameter]... another session, \ext the
# extended protocol, \second a session of postgres beside this one. Recorded from 18.6 (tests/acting_role.rs).
\db set
create role cal login password 'pw'; create role mem; create role noset; grant mem to cal; grant noset to cal with set false; create role own login password 'pw'; create role bob login superuser password 'pw'; create schema c authorization cal; grant all on schema public to cal, own, mem; create table secret(x int); insert into secret values (42);
\login cal
-- set_config
select set_config('role', 'postgres', false); select current_user; select set_config('ROLE', 'postgres', true); select set_config('role', 'nobody_there', false); select set_config('role', 'noset', false); select set_config('role', 'mem', false); select current_user, session_user; select set_config('role', 'none', false); select current_user; select set_config('role', null, false); select set_config('role', '', false); select set_config('session_authorization', 'postgres', false); select set_config('session_authorization', 'mem', false); select set_config('session_authorization', 'cal', false); select set_config('session_authorization', 'default', false); select set_config('session_authorization', null, false); select set_config('is_superuser', 'on', false); select session_user, current_user, current_setting('is_superuser');
-- set
set role postgres; set role nobody_there; set role noset; set role mem; select current_user; reset role; set local role mem; begin; set local role mem; select current_user; commit; select current_user; set session authorization postgres; set session authorization mem; set session authorization cal; set session authorization default; reset session authorization; set is_superuser = on; reset is_superuser; set role = 'postgres'; set role to mem; select current_user; reset all; select current_user; discard all; select current_user; set session_authorization = 'postgres'; set role to default; set "role" = none; set role none;
-- pg_settings
select name, setting from pg_settings where name in ('role', 'session_authorization', 'is_superuser'); select current_user;
-- function clauses
create function c.f1() returns text language sql set role = postgres as 'select current_user::text'; create function c.f1p() returns text language plpgsql set role = postgres as 'begin return current_user; end'; create function c.f2() returns text language sql set role = mem as 'select current_user::text'; create function c.f3() returns text language sql set session_authorization = postgres as 'select session_user::text'; create function c.f4() returns text language sql set role = nobody_there as 'select 1::text'; create function c.f5() returns text language sql as 'select current_user::text'; create function c.f6() returns text language sql set is_superuser = on as 'select 1::text';
select proname, proconfig from pg_proc where pronamespace = 'c'::regnamespace order by 1; select c.f1(); select c.f1p(); select c.f2(); select c.f3(); select c.f4(); select current_user;
alter function c.f5() set role = postgres; select c.f5(); alter function c.f5() set role = mem; select c.f5(); alter function c.f5() reset role; select c.f5(); alter function c.f5() set session_authorization = 'postgres'; select c.f5(); alter function c.f5() reset all; alter function c.f5() set role from current; select proconfig from pg_proc where proname = 'f5'; set role mem; create function public.f7() returns text language sql set role from current as 'select current_user::text'; reset role; select public.f7(); select proconfig from pg_proc where proname = 'f7'; alter function c.f5() set is_superuser = 'on'; alter function c.f5() set role = nobody_there; alter function c.f5() set role to default; alter routine c.f5() set role = postgres;
create procedure c.p1() language plpgsql set role = postgres as 'begin raise notice ''%'', current_user; end'; call c.p1(); create procedure c.p2() language sql set role = mem as 'select current_user'; call c.p2(); create procedure c.p3() language plpgsql set role = mem as 'begin raise notice ''%'', current_user; end'; call c.p3(); select current_user;
\db code
create role cal login password 'pw'; create role mem; create role noset; grant mem to cal; grant noset to cal with set false; create role own login password 'pw'; create schema c authorization cal; grant all on schema public to cal, own, mem; create role bob login superuser password 'pw'; grant own to cal;
\login cal
-- inside code
do $$ begin perform set_config('role', 'postgres', false); end $$; do $$ begin set role postgres; end $$; do $$ begin set local role postgres; end $$; do $$ begin execute 'set role postgres'; end $$; do $$ begin set role mem; raise notice '%', current_user; end $$; select current_user; reset role; do $$ begin set local role mem; raise notice '%', current_user; end $$; select current_user; do $$ begin execute 'set session authorization postgres'; end $$; do $$ begin set session authorization postgres; end $$; do $$ begin set is_superuser = on; end $$;
do $$ begin begin perform set_config('role', 'mem', false); raise exception 'x'; exception when others then raise notice '%', current_user; end; end $$; select current_user;
create function c.g1() returns text language sql as $$ select set_config('role', 'postgres', false) $$; select c.g1(); create function c.g2() returns text language sql as $$ set role postgres; select current_user::text $$; select c.g2(); create function c.g3() returns text language sql as $$ set role mem; select current_user::text $$; select c.g3(); select current_user; reset role; create function c.g4() returns text language plpgsql as $$ begin set role mem; return current_user; end $$; select c.g4(); select current_user; reset role; create function c.g5() returns text language plpgsql set role = mem as $$ begin set role own; return current_user; end $$; select c.g5(); select current_user; reset role; create procedure c.q1() language plpgsql as $$ begin set role mem; commit; raise notice '%', current_user; set local role own; raise notice '%', current_user; commit; raise notice '%', current_user; end $$; call c.q1(); select current_user; reset role; create procedure c.q2() language sql as $$ set role mem $$; call c.q2(); select current_user; reset role;
-- definer
create function c.d1() returns text language sql security definer as $$ select set_config('role', 'mem', false) $$; select c.d1(); create function c.d1s() returns text language sql stable security definer as $$ select set_config('session_authorization', 'cal', false) $$; select c.d1s(); select * from c.d1s(); select current_user; 
create function c.d2() returns text language plpgsql security definer as $$ begin set role mem; return current_user; end $$; select c.d2(); create function c.d3() returns text language plpgsql security definer set role = mem as $$ begin return current_user; end $$; select c.d3(); create function c.d4() returns text language plpgsql security definer as $$ begin reset role; return current_user; end $$; select c.d4(); create function c.d5() returns text language plpgsql security definer as $$ begin perform set_config('session_authorization', 'cal', false); return current_user; end $$; select c.d5(); create function c.d6() returns text language plpgsql security definer as $$ begin perform set_config('role', 'none', false); return current_user; end $$; select c.d6(); create function c.d7() returns text language plpgsql security definer as $$ begin reset all; return current_user; end $$; select c.d7(); select current_user; create function c.d8() returns text language sql security definer set role = mem as $$ select current_user::text $$; select c.d8(); create function c.d9() returns text language plpgsql security definer as $$ begin return c.g4(); end $$; select c.d9(); select current_user;
-- transactions
begin; set role mem; savepoint a; set role own; select current_user; rollback to a; select current_user, current_setting('is_superuser'); rollback; select current_user; begin; select set_config('role', 'mem', true); commit; select current_user; begin; set role mem; select 1/0; rollback; select current_user; begin; set role mem; commit; select current_user; reset role; begin; set role mem; select set_config('role', 'postgres', false); rollback; select current_user;
-- login
\login postgres
alter role own set role = 'postgres'; alter role own set role = 'mem'; alter role cal set role = 'postgres'; alter role cal set session_authorization = 'postgres'; alter role cal set is_superuser = 'on'; alter database acting_role set role = 'postgres'; select rolname, rolconfig from pg_roles where rolconfig is not null order by 1; select setrole::regrole, setconfig from pg_db_role_setting order by 1; create role later;
\login cal
select current_user, session_user; reset role; select current_user;
\login postgres
alter database acting_role reset role; alter role cal reset all; alter role cal set role = 'mem'; alter role bob set role = 'mem';
\login cal
select current_user, session_user, current_setting('role'); reset role; select current_user; set role none; select current_user; discard all; select current_user; reset all; select current_user;
\login bob
select current_user, session_user, current_setting('is_superuser'); reset role; select current_user; set role none; select current_user, current_setting('is_superuser'); set session authorization cal; select current_user, session_user, current_setting('is_superuser'); set role mem; select current_user; set role postgres; reset session authorization; select current_user, session_user, current_setting('is_superuser');
alter role cal set role = 'gone'; alter role cal set role = 'later'; drop role later;
\login cal
select current_user;
alter role cal set role = 'postgres'; alter role cal set role = 'mem'; alter role cal set session_authorization = 'cal'; alter role cal set role = 'nobody'; alter role cal set is_superuser = on; alter role cal reset role;
\db superusers
create role cal login password 'pw'; create role mem; create role gr login password 'pw'; grant mem to cal; create schema c authorization cal; grant all on schema public to cal, gr; grant set on parameter session_replication_role to gr; create role su login superuser password 'pw'; create table t(a int); 
\login cal
-- ordinary
set session_replication_role = replica; select set_config('session_replication_role', 'replica', false); set log_statement = 'all'; show data_directory; select current_setting('data_directory'); select count(*) from pg_settings where name = 'data_directory'; select count(*) > 0 from pg_settings where sourcefile is not null; alter role cal set session_replication_role = 'replica'; alter role cal set log_statement = 'all'; alter role cal set work_mem = '1MB';
create function c.a1() returns text language sql set session_replication_role = replica as 'select current_setting(''session_replication_role'')'; select c.a1(); create function c.a2() returns text language sql as 'select current_setting(''session_replication_role'')'; alter function c.a2() set session_replication_role = replica; select c.a2(); do $$ begin set session_replication_role = replica; end $$; do $$ begin perform set_config('log_statement', 'all', false); end $$; do $$ begin set log_statement = 'all'; end $$; 
create function c.sd() returns text language plpgsql security definer as $$ declare r text := ''; begin begin set session_replication_role = replica; r := r || 'set '; exception when others then r := r || sqlerrm; end; begin perform set_config('log_statement', 'all', false); r := r || 'conf '; exception when others then r := r || sqlerrm; end; begin perform current_setting('data_directory'); r := r || 'show '; exception when others then r := r || sqlerrm; end; return r || (select count(*) from pg_settings where name = 'data_directory') || current_setting('is_superuser') || current_user; end $$; create function c.sds() returns text language sql security definer as $$ select set_config('session_replication_role', 'replica', false) $$; create function c.sdc() returns text language sql security definer set session_replication_role = replica as 'select 1::text'; grant execute on all functions in schema c to public; grant usage on schema c to public; select c.sd();
\login su
-- superuser calls ordinary definer
select c.sd(); select c.sds(); select * from c.sds(); select c.sdc(); set role cal; set session_replication_role = replica; show data_directory; select current_setting('is_superuser'); reset role; begin; set local role cal; select set_config('log_statement', 'all', true); rollback; create function c.up() returns text language plpgsql security definer as $$ begin set local session_replication_role = replica; return current_setting('session_replication_role') || (current_setting('data_directory') <> '') || current_setting('is_superuser') || current_user; end $$; create function c.upc() returns text language sql security definer set session_replication_role = replica as $$ select current_setting('session_replication_role') $$; create function c.ups() returns text language sql security definer as $$ select set_config('session_replication_role', 'replica', true) $$; create function c.nod() returns text language sql set session_replication_role = replica as $$ select current_setting('session_replication_role') $$;
\login cal
-- ordinary calls superuser definer
select c.up(); select c.upc(); select c.ups(); select * from c.ups(); select c.nod(); show session_replication_role; show data_directory;
\login gr
-- granted
set session_replication_role = replica; show session_replication_role; reset session_replication_role; select set_config('session_replication_role', 'replica', false); reset session_replication_role; alter role gr set session_replication_role = 'replica'; create function g1() returns text language sql set session_replication_role = replica as 'select current_setting(''session_replication_role'')'; select g1(); do $$ begin set local session_replication_role = replica; raise notice '%', current_setting('session_replication_role'); end $$; 
\login gr
show session_replication_role;
\db stored
create role cal login password 'pw';
\login postgres
alter role cal set log_statement = 'none'; alter role cal set work_mem = '2MB'; alter role cal set role = 'gone_role'; alter role cal set work_mem = 'bad'; alter role cal set session_authorization = 'gone_role';
\login cal
show work_mem; alter role cal reset log_statement; alter role cal set log_statement = default; alter role cal reset all; select rolconfig from pg_roles where rolname = 'cal'; alter role cal reset work_mem; alter role cal reset role;
\db login
create role cal login password 'pw'; create role mem; create role noset; grant mem to cal; grant noset to cal with set false; create role bob login superuser password 'pw'; create role gr login password 'pw'; grant set on parameter log_statement to gr;
\login cal options=-c\ role=postgres
\login cal role=postgres
\login cal ROLE=postgres
\login cal role=noset
\login cal role=nobody
\login cal session_authorization=postgres
\login cal session_authorization=mem
\login cal is_superuser=on
\login cal options=-c\ is_superuser=on
\login cal log_statement=all
\login cal session_replication_role=replica
\login cal options=-c\ session_replication_role=replica
\login bob role=nobody
\login cal role=mem
select current_user, session_user, current_setting('is_superuser');
reset role; select current_user, session_user, current_setting('is_superuser');
set role none; select current_user, session_user, current_setting('is_superuser');
discard all; select current_user, session_user, current_setting('is_superuser');
set session authorization default; select current_user, session_user, current_setting('is_superuser');
reset all; select current_user, session_user, current_setting('is_superuser');
\login cal session_authorization=cal
select current_user, session_user, current_setting('is_superuser');
\login cal role=none
select current_user, session_user, current_setting('is_superuser');
\login cal role=default
\login bob session_authorization=cal
select current_user, session_user, current_setting('is_superuser');
set role postgres; reset session authorization; select current_user, session_user, current_setting('is_superuser');
set session authorization bob; select current_user, session_user, current_setting('is_superuser');
set session authorization default; select current_user, session_user, current_setting('is_superuser');
\login bob role=cal
select current_user, session_user, current_setting('is_superuser');
reset role; select current_user, session_user, current_setting('is_superuser');
set role none; select current_user, session_user, current_setting('is_superuser');
set log_statement = 'none'; set session_replication_role = replica; show session_replication_role;
\login bob role=cal log_statement=none
select current_user, session_user, current_setting('is_superuser');
show log_statement; 
\login gr log_statement=none
select current_user, session_user, current_setting('is_superuser');
set log_statement = 'none'; show log_statement;
\login bob session_replication_role=replica
show session_replication_role; set role cal; reset session_replication_role; show session_replication_role;
\db going on
create role cal login password 'pw'; create role mem; create role other; grant mem to cal; create role bob login superuser password 'pw'; grant all on schema public to cal, mem; create table rl(o text, x int); insert into rl values ('cal', 1), ('mem', 2), ('postgres', 3); alter table rl enable row level security; create policy p on rl using (o = current_user); grant select on rl to cal, mem; create table onlymem(x int); insert into onlymem values (7); grant select on onlymem to mem;
\login cal
-- a routine goes on as the role it set
create function r1() returns text language plpgsql as $$ declare a text; b text; begin select string_agg(x::text, ',') into a from rl; set role mem; select string_agg(x::text, ',') into b from rl; return a || ' ' || b || ' ' || current_user || (select x from onlymem); end $$; select r1(); select current_user; select r1(); reset role; select r1(); reset role; create function r2(who text) returns text language plpgsql as $$ begin perform set_config('role', who, true); return current_user || (select string_agg(x::text, ',') from rl); end $$; select r2('mem'), r2('none'), r2('cal'); select r2('postgres'); select r2('other'); select current_user; select r2(w) from (values ('mem'), ('none')) v(w);
prepare q as select current_user, x from rl; execute q; set role mem; execute q; select count(*) from onlymem; reset role; execute q; select count(*) from onlymem; deallocate q; select set_config('role', 'mem', false), current_user; select current_user; reset role;
-- a statement that fails, savepoints and a prepared transaction
select set_config('role', 'mem', false), 1 / (select 0); select current_user; begin; select set_config('role', 'mem', false); savepoint a; select set_config('role', 'none', false); select 1/0; rollback to a; select current_user; commit; select current_user; reset role; begin; set local role mem; create table ptab(x int); prepare transaction 'pt'; select current_user; commit prepared 'pt'; select gid, owner from pg_prepared_xacts; set role mem; commit prepared 'pt'; reset role; select relowner::regrole from pg_class where relname = 'ptab'; do $$ begin set role mem; begin set role none; perform 1/0; exception when others then null; end; raise notice '%', current_user; end $$; select current_user; reset role;
\ext select set_config('role', 'postgres', false)
\ext set role postgres
\ext set role mem
\ext select current_user
\ext reset role
\ext set session authorization postgres
-- a view's owner, an index's and a materialized view's functions
create function imm(int) returns int language plpgsql immutable as $$ begin perform set_config('role', 'mem', false); return $1; end $$; create table ti(x int); insert into ti values (1); create index on ti (imm(x)); select current_user; create materialized view mv as select imm(1) as i with no data; refresh materialized view mv; select current_user; create function trg() returns trigger language plpgsql as $$ begin set local role mem; new.x := length(current_user); return new; end $$; create table tt(x int); create trigger t before insert on tt for each row execute function trg(); insert into tt values (0) returning x, current_user; select current_user; create view vm as select r2('mem') as r; select * from vm; select current_user;
\login bob
-- by whom it was, not by its name
create role tmp; grant tmp to cal; set session authorization cal; set role tmp; select current_user;
\second alter role tmp rename to tmp2
select current_user; show role; set role tmp2; select current_user; reset role; reset session authorization; select current_user, session_user;
\db its name taken
create role cal login password 'pw'; create role bob login superuser password 'pw'; create role mem superuser; create role own superuser; create role other; grant all on schema public to public;
\login cal
\second alter role cal rename to tmp; create role cal superuser; grant cal to tmp
set role cal; select current_user, session_user; reset role; select current_user, session_user, current_setting('is_superuser');
\second revoke cal from tmp
select current_user, session_user; set role postgres; create role tmp2;
\login bob
begin; select 1;
\second alter role bob nosuperuser
set session authorization postgres; rollback; select current_user, session_user;
\second alter role bob superuser
set role other; begin; set local role mem; set role own; commit; show is_superuser; reset role; begin; set local session authorization tmp; set role other; commit; select current_user; show is_superuser;
\db parameters nobody knows
create role cal login password 'pw'; grant all on schema public to public;
\login cal
alter role cal set my.thing = 'x'; alter role cal set auto_explain.log_min_duration = 0; create function f1() returns text language sql set my.thing = 'a' as 'select 1::text'; do $$ declare x text; begin execute 'show data_directory' into x; end $$; set my.thing = 'x'; show my.thing;
\login postgres
alter role cal set my.thing = 'y';
\login cal
show my.thing; alter role cal reset my.thing; alter role cal reset all; select rolconfig from pg_roles where rolname = 'cal';
\db the login decides, the most specific setting wins
create role cal login password 'pw'; create role bob login superuser password 'pw'; create role mem; alter role cal in database acting_role set work_mem = '1MB'; alter role cal set work_mem = '2MB'; alter role cal set role = 'mem'; alter role cal in database acting_role set role = 'cal'; grant mem to cal; alter database acting_role set work_mem = '3MB'; alter database acting_role set log_statement = 'none';
\login cal
show work_mem; show log_statement; select current_user;
\login bob
show work_mem; set session authorization cal; set session authorization mem; select current_user, session_user; set session authorization postgres; reset session authorization; select current_user, session_user;
\db after its own changes, rights taken away by others count
create role cal login createrole password 'pw'; create role bob login superuser password 'pw'; create role mem; create role own; grant mem, own to cal; grant all on schema public to public; grant create on database acting_role to cal; grant set on parameter log_statement to cal;
\login cal
begin; create table t1(a int); set role mem; reset role; set local log_statement = 'all';
\second revoke mem from cal; revoke set on parameter log_statement from cal
create table t3(a int); savepoint a; set role mem; rollback to a; select set_config('role', 'mem', false); rollback to a; set local log_statement = 'none'; rollback to a; select set_config('log_statement', 'none', true); rollback to a; do $$ begin set role mem; end $$; rollback to a; set role own; select current_user; rollback;
\second grant mem to cal
begin; create role later; grant later to cal; set role later; select current_user; reset role;
\second revoke mem from cal
create temp table t4(a int); set role later; select current_user; reset role; savepoint a; set role mem; rollback to a; commit; set role later; select current_user; reset role;
\login bob
begin; create table t2(a int);
\second alter role bob nosuperuser
savepoint a; set session authorization postgres; rollback to a; set log_statement = 'none'; rollback to a; set role mem; rollback; select current_user, session_user;
\db stored within a definer function, libraries, FROM CURRENT
create role cal login password 'pw'; create role mem; grant mem to cal; grant all on schema public to public;
\login cal
create function d1() returns void language plpgsql security definer as $$ begin alter role cal set role = mem; end $$; select d1(); create function d2() returns void language plpgsql security definer as $$ begin alter role cal reset role; end $$; alter role cal set role = mem; select d2(); alter role cal reset role; select d2(); create function d3() returns void language plpgsql security definer as $$ begin alter function d1() set role = mem; end $$; select d3(); select rolconfig from pg_roles where rolname = 'cal'; load 'auto_explain'; load '$libdir/auto_explain'; load '$libdir/plugins/a/b'; create function f1() returns int language sql set data_directory from current as 'select 1'; set data_directory from current; create function f2() returns int language sql set work_mem = '1MB' as 'select 1'; alter function f2() reset my.thing; alter function f2() reset nothing; alter function f2() reset log_statement; alter function f2() reset work_mem; alter role cal set work_mem = '1MB'; alter role cal reset my.thing; alter role cal reset nothing; alter role cal reset log_statement; alter role all set work_mem = '1MB'; set auto_explain.log_analyze = on; show auto_explain.log_analyze;
\db a library doesn't take what an ordinary role set before it was loaded
create role cal login password 'pw';
\login postgres
set session authorization cal; set auto_explain.log_level = 'notice'; reset session authorization; begin; set local auto_explain.log_level = 'debug1'; commit; set auto_explain.log_nested_statements = on; load 'auto_explain'; show auto_explain.log_level; show auto_explain.log_nested_statements;
\login cal auto_explain.log_min_duration=7
load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
reset auto_explain.log_min_duration; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
set auto_explain.log_min_duration = 9; reset auto_explain.log_min_duration; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
set auto_explain.log_min_duration = 9; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
\second alter role cal superuser
set auto_explain.log_min_duration = 9;
\second alter role cal nosuperuser
load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
reset auto_explain.log_min_duration; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
\second alter role cal superuser
set auto_explain.log_min_duration = 9; reset auto_explain.log_min_duration;
\second alter role cal nosuperuser
load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal
set auto_explain.log_min_duration = 9; reset auto_explain.log_min_duration; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal
begin; set auto_explain.log_min_duration = 9; commit; begin; reset auto_explain.log_min_duration; rollback; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
\login cal auto_explain.log_min_duration=7
reset all; load '$libdir/plugins/auto_explain'; show auto_explain.log_min_duration;
