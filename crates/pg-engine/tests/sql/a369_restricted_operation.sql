-- What a security-restricted operation (a REFRESH of another role's view here) is not let do to the session it runs in:
-- a temporary table would stay in front of the caller's own.
create role a369_r; create schema s; grant all on schema s to a369_r;
create table s.log(t text); grant all on s.log to a369_r; create sequence s.q; grant all on s.q to a369_r;
create function s.t(q text) returns text language plpgsql as $$ begin execute q; return 'ok'; exception when others then return sqlerrm; end $$;
create function s.f(int) returns int language plpgsql immutable as $$ declare q text; r text; begin
 foreach q in array array['create temp table tt(a int)','create temp view tv as select 1','create temp sequence ts','create table pg_temp.t2(a int)','create temp table t3 as select 1 a','create function pg_temp.f() returns int language sql return 1','create type pg_temp.e as enum (''a'')','prepare p as select 1','deallocate all','listen l','unlisten l','notify n','discard plans','discard all','close all','set role a369_r','set session authorization a369_r','reset role','set local search_path = s','declare c cursor with hold for select 1','create temp table tt5(a int) on commit drop','grant a369_r to a369_r','create table s.n(a int)','drop table s.n','truncate s.log','lock s.log','comment on table s.log is ''x''','select pg_notify(''a'',''b'')','select pg_advisory_lock(1)','select set_config(''role'',''a369_r'',false)','explain select 1','alter table s.log rename to log','select 1'] loop
   r := s.t(q); raise notice '% : %', q, r; end loop; return 1; end $$;
create function s.wrap(int) returns int language plpgsql volatile as 'begin return s.f($1); end';
create table s.a(a int); insert into s.a values (1); alter table s.a owner to a369_r; 
create materialized view s.m as select s.wrap(1) with no data; alter materialized view s.m owner to a369_r; refresh materialized view s.m;
select relname from pg_class where relpersistence = 't' and relname like 't%' order by 1;
create materialized view s.tv as select s.wrap(1);

-- what the owner's code finds there (nothing by an unqualified name but the system's) and leaves behind
create table public.a369_here(a int); insert into public.a369_here values (1); grant all on public.a369_here to a369_r; create function public.a369_help() returns int language sql as 'select 1';
create function s.pl() returns int language plpgsql as 'begin return (select count(*) from a369_here); end'; create function s.pls() returns int language plpgsql as 'begin insert into a369_here values (2); return 1; end'; create function s.sq() returns bigint language sql as 'select count(*) from a369_here'; create function s.call() returns int language plpgsql as 'begin return a369_help(); end';
select s.pl(), s.sq(), s.call();
create function s.one(q text) returns text language plpgsql as $$ declare r text; begin execute q into r; return coalesce(r, 'null'); exception when others then return sqlerrm; end $$;
create function s.look() returns int language plpgsql as $$ declare q text; begin
 foreach q in array array['select s.pl()','select s.pls()','select s.sq()','select s.call()','select current_setting(''search_path'')','select set_config(''work_mem'', ''65kB'', false)','select set_config(''search_path'', ''s'', false)','select set_config(''a369.b'', ''left'', false)','select set_config(''row_security'', ''off'', false)','select set_config(''client_encoding'', ''LATIN1'', false)','select set_config(''default_transaction_read_only'', ''on'', false)','select nextval(''s.q'') > 0','select pg_advisory_lock(369)'] loop
   raise notice '% : %', q, s.one(q); end loop; return 1; end $$;
create materialized view s.ml as select s.look() with no data; alter materialized view s.ml owner to a369_r; refresh materialized view s.ml;
select current_user, session_user, current_setting('search_path'), current_setting('work_mem'), current_setting('a369.b', true), current_setting('row_security'), current_setting('client_encoding'), current_setting('default_transaction_read_only');
select count(*) from pg_locks where locktype = 'advisory' and objid = 369; select pg_advisory_unlock(369), currval('s.q') > 0; select count(*) from pg_prepared_statements where name like 'a369%'; select count(*) from pg_listening_channels();
drop table public.a369_here; drop function public.a369_help();

drop function pg_temp.f(); drop type pg_temp.e; drop schema s cascade; drop role a369_r;
