-- The kinds of object, one or more of each: `ow`'s, in `so`'s schema `sc` (`ow` has CREATE on `sp` alone).
create role ow login password 'pw'; create role so login password 'pw'; create role lo login password 'pw'; create role cr login password 'pw'; create role mem login password 'pw'; create role noi login password 'pw'; create role nw login password 'pw'; create role su superuser;
grant ow to mem; grant ow to noi with inherit false, set true; 
revoke all on schema public from public; create schema sc authorization so; create schema sp authorization so; create schema own authorization ow; grant usage on schema sc, sp to public; grant create on schema sc, sp to cr; grant create on database object_rights to cr; grant create on schema sp to ow; grant create on schema public to cr;
grant nw to ow, mem, cr, lo, so with inherit false, set true; grant create on schema sc to nw;
create table sc.t(a int, b text, constraint ck check (a > 0)); create table sc.pt(a int primary key); alter table sc.t add constraint fk foreign key (a) references sc.pt; create view sc.v as select 1 x; create materialized view sc.mv as select 1 y; create sequence sc.sq; create index ix on sc.t(b);
create function sc.trg() returns trigger language plpgsql as 'begin return new; end'; create function sc.etrg() returns event_trigger language plpgsql as 'begin end';
create trigger tr before insert on sc.t for each row execute function sc.trg(); create rule ru as on insert to sc.t do also nothing; create policy po on sc.t; create statistics sc.st on a, b from sc.t;
create type sc.ty as (a int); create type sc.en as enum ('a'); create type sc.rg as range (subtype = int); create domain sc.dm as int constraint dck check (value > 0); create type sc.bt; create function sc.btin(cstring) returns sc.bt language internal strict immutable as 'int4in'; create function sc.btout(sc.bt) returns cstring language internal strict immutable as 'int4out'; create type sc.bt (input = sc.btin, output = sc.btout, like = int4); create type sc.sh;
create function sc.f() returns int language sql as 'select 1'; create procedure sc.pr() language sql as ''; create aggregate sc.agg(int) (sfunc = int4pl, stype = int); create function sc.eqf(int, int) returns bool language sql immutable as 'select true'; create operator sc.=== (function = sc.eqf, leftarg = int, rightarg = int);
create collation sc.co from "C"; create conversion sc.cv for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8; create text search dictionary sc.di (template = simple); create text search configuration sc.cf (copy = pg_catalog.simple); create text search parser sc.pa (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype); create text search template sc.tt (lexize = dsimple_lexize);
create operator family sc.of using btree; create operator class sc.oc for type int using btree family sc.of as storage int;
create schema s1; create foreign data wrapper fd; create server se foreign data wrapper fd; create user mapping for public server se; create foreign table sc.ft(a int) server se; create language la handler plpgsql_call_handler; create publication pu; create event trigger et on ddl_command_start execute function sc.etrg(); alter event trigger et disable; create access method am type index handler bthandler; create cast (sc.en as int) with inout; create transform for sc.ty language plpgsql (from sql with function prsd_lextype(internal));
create database db1; select lo_create(4711);
do $$ declare x text; begin foreach x in array array['table sc.t','table sc.pt','view sc.v','materialized view sc.mv','sequence sc.sq','type sc.ty','type sc.en','type sc.rg','domain sc.dm','type sc.bt','type sc.sh','function sc.f()','procedure sc.pr()','aggregate sc.agg(int)','operator sc.===(int,int)','collation sc.co','conversion sc.cv','text search dictionary sc.di','text search configuration sc.cf','operator family sc.of using btree','operator class sc.oc using btree','statistics sc.st','schema s1','foreign data wrapper fd','server se','foreign table sc.ft','language la','publication pu','database db1','large object 4711','function sc.trg()'] loop begin execute 'alter ' || x || ' owner to ' || case when x like 'foreign data%' then 'su' else 'ow' end; exception when others then raise notice '%: %', x, sqlerrm; end; end loop; end $$;

-- (An extension of `xo`'s, whom all are members of: ALTER EXTENSION asks for it first, then for the object.)
create role xo; create schema xs; grant usage on schema xs to public; grant xo to lo, cr, ow, mem, noi, so; grant create on database object_rights to xo; set role xo; create extension hstore schema xs; reset role; revoke create on database object_rights from xo;

-- commands
-- rename
alter table sc.t rename to z
alter foreign table sc.ft rename to z
alter view sc.v rename to z
alter materialized view sc.mv rename to z
alter sequence sc.sq rename to z
alter index sc.ix rename to z
alter type sc.ty rename to z
alter type sc.en rename to z
alter type sc.rg rename to z
alter type sc.rg_multirange rename to z
alter type sc.bt rename to z
alter domain sc.dm rename to z
alter type sc.dm rename to z
alter function sc.f() rename to z
alter procedure sc.pr() rename to z
alter routine sc.f() rename to z
alter aggregate sc.agg(int) rename to z
alter function sc.agg(int) rename to z
alter collation sc.co rename to z
alter conversion sc.cv rename to z
alter text search dictionary sc.di rename to z
alter text search configuration sc.cf rename to z
alter text search parser sc.pa rename to z
alter text search template sc.tt rename to z
alter operator family sc.of using btree rename to z
alter operator class sc.oc using btree rename to z
alter statistics sc.st rename to z
alter schema s1 rename to z
alter schema public rename to z
alter foreign data wrapper fd rename to z
alter server se rename to z
alter language la rename to z
alter publication pu rename to z
alter event trigger et rename to z
alter access method am rename to z
alter extension plpgsql rename to z
alter table sc.t rename a to z
alter view sc.v rename x to z
alter materialized view sc.mv rename y to z
alter foreign table sc.ft rename a to z
alter type sc.ty rename attribute a to z
alter type sc.en rename value 'a' to 'z'
alter table sc.t rename constraint ck to z
alter domain sc.dm rename constraint dck to z
alter trigger tr on sc.t rename to z
alter rule ru on sc.t rename to z
alter policy po on sc.t rename to z
alter role nw rename to z
alter table sc.v rename to z
alter table sc.ix rename to z
alter table sc.sq rename to z
alter table if exists sc.nono rename to z
alter type sc.nono rename to z
alter table sc.t rename to v
alter schema s1 rename to sc
alter schema s1 rename to pg_x
alter type sc.ty rename to en
alter function sc.f() rename to f
alter database db1 rename to postgres
alter schema nono rename to z
alter schema sc rename to z
alter database nono rename to z
alter schema pg_catalog rename to z
alter database db1 rename to z
-- set schema
alter table sc.t set schema sp
alter foreign table sc.ft set schema sp
alter view sc.v set schema sp
alter materialized view sc.mv set schema sp
alter sequence sc.sq set schema sp
alter index sc.ix set schema sp
alter type sc.ty set schema sp
alter type sc.en set schema sp
alter type sc.rg set schema sp
alter type sc.rg_multirange set schema sp
alter type sc.bt set schema sp
alter domain sc.dm set schema sp
alter type sc.dm set schema sp
alter function sc.f() set schema sp
alter procedure sc.pr() set schema sp
alter routine sc.f() set schema sp
alter aggregate sc.agg(int) set schema sp
alter function sc.agg(int) set schema sp
alter operator sc.===(int, int) set schema sp
alter collation sc.co set schema sp
alter conversion sc.cv set schema sp
alter text search dictionary sc.di set schema sp
alter text search configuration sc.cf set schema sp
alter text search parser sc.pa set schema sp
alter text search template sc.tt set schema sp
alter operator family sc.of using btree set schema sp
alter operator class sc.oc using btree set schema sp
alter statistics sc.st set schema sp
-- set schema same
alter table sc.t set schema sc
alter foreign table sc.ft set schema sc
alter view sc.v set schema sc
alter materialized view sc.mv set schema sc
alter sequence sc.sq set schema sc
alter index sc.ix set schema sc
alter type sc.ty set schema sc
alter type sc.en set schema sc
alter type sc.rg set schema sc
alter type sc.rg_multirange set schema sc
alter type sc.bt set schema sc
alter domain sc.dm set schema sc
alter type sc.dm set schema sc
alter function sc.f() set schema sc
alter procedure sc.pr() set schema sc
alter routine sc.f() set schema sc
alter aggregate sc.agg(int) set schema sc
alter function sc.agg(int) set schema sc
alter operator sc.===(int, int) set schema sc
alter collation sc.co set schema sc
alter conversion sc.cv set schema sc
alter text search dictionary sc.di set schema sc
alter text search configuration sc.cf set schema sc
alter text search parser sc.pa set schema sc
alter text search template sc.tt set schema sc
alter operator family sc.of using btree set schema sc
alter operator class sc.oc using btree set schema sc
alter statistics sc.st set schema sc
-- set schema missing
alter table sc.t set schema nono
alter foreign table sc.ft set schema nono
alter view sc.v set schema nono
alter materialized view sc.mv set schema nono
alter sequence sc.sq set schema nono
alter index sc.ix set schema nono
alter type sc.ty set schema nono
alter type sc.en set schema nono
alter type sc.rg set schema nono
alter type sc.rg_multirange set schema nono
alter type sc.bt set schema nono
alter domain sc.dm set schema nono
alter type sc.dm set schema nono
alter function sc.f() set schema nono
alter procedure sc.pr() set schema nono
alter routine sc.f() set schema nono
alter aggregate sc.agg(int) set schema nono
alter function sc.agg(int) set schema nono
alter operator sc.===(int, int) set schema nono
alter collation sc.co set schema nono
alter conversion sc.cv set schema nono
alter text search dictionary sc.di set schema nono
alter text search configuration sc.cf set schema nono
alter text search parser sc.pa set schema nono
alter text search template sc.tt set schema nono
alter operator family sc.of using btree set schema nono
alter operator class sc.oc using btree set schema nono
alter statistics sc.st set schema nono
-- owner
alter table sc.t owner to nw
alter foreign table sc.ft owner to nw
alter view sc.v owner to nw
alter materialized view sc.mv owner to nw
alter sequence sc.sq owner to nw
alter type sc.ty owner to nw
alter type sc.en owner to nw
alter type sc.rg owner to nw
alter type sc.bt owner to nw
alter type sc.sh owner to nw
alter domain sc.dm owner to nw
alter type sc.dm owner to nw
alter function sc.f() owner to nw
alter procedure sc.pr() owner to nw
alter routine sc.f() owner to nw
alter aggregate sc.agg(int) owner to nw
alter function sc.agg(int) owner to nw
alter operator sc.===(int, int) owner to nw
alter collation sc.co owner to nw
alter conversion sc.cv owner to nw
alter text search dictionary sc.di owner to nw
alter text search configuration sc.cf owner to nw
alter operator family sc.of using btree owner to nw
alter operator class sc.oc using btree owner to nw
alter statistics sc.st owner to nw
alter schema s1 owner to nw
alter schema public owner to nw
alter foreign data wrapper fd owner to nw
alter server se owner to nw
alter language la owner to nw
alter publication pu owner to nw
alter event trigger et owner to nw
alter database db1 owner to nw
alter large object 4711 owner to nw
alter tablespace pg_default owner to nw
alter event trigger et owner to su
alter foreign data wrapper fd owner to su
-- owner same
alter table sc.t owner to ow
alter foreign table sc.ft owner to ow
alter view sc.v owner to ow
alter materialized view sc.mv owner to ow
alter sequence sc.sq owner to ow
alter type sc.ty owner to ow
alter type sc.en owner to ow
alter type sc.rg owner to ow
alter type sc.bt owner to ow
alter type sc.sh owner to ow
alter domain sc.dm owner to ow
alter type sc.dm owner to ow
alter function sc.f() owner to ow
alter procedure sc.pr() owner to ow
alter routine sc.f() owner to ow
alter aggregate sc.agg(int) owner to ow
alter function sc.agg(int) owner to ow
alter operator sc.===(int, int) owner to ow
alter collation sc.co owner to ow
alter conversion sc.cv owner to ow
alter text search dictionary sc.di owner to ow
alter text search configuration sc.cf owner to ow
alter operator family sc.of using btree owner to ow
alter operator class sc.oc using btree owner to ow
alter statistics sc.st owner to ow
alter schema s1 owner to ow
alter schema public owner to su
alter foreign data wrapper fd owner to su
alter server se owner to ow
alter language la owner to ow
alter publication pu owner to ow
alter event trigger et owner to su
alter database db1 owner to ow
alter large object 4711 owner to ow
-- drop
drop table sc.t cascade
drop foreign table sc.ft cascade
drop view sc.v cascade
drop materialized view sc.mv cascade
drop sequence sc.sq cascade
drop index sc.ix cascade
drop type sc.ty cascade
drop type sc.en cascade
drop type sc.rg cascade
drop type sc.bt cascade
drop type sc.sh cascade
drop domain sc.dm cascade
drop type sc.dm cascade
drop function sc.f() cascade
drop procedure sc.pr() cascade
drop routine sc.f() cascade
drop aggregate sc.agg(int) cascade
drop operator sc.===(int, int) cascade
drop collation sc.co cascade
drop conversion sc.cv cascade
drop text search dictionary sc.di cascade
drop text search configuration sc.cf cascade
drop text search parser sc.pa cascade
drop text search template sc.tt cascade
drop statistics sc.st cascade
drop schema s1 cascade
drop schema public cascade
drop foreign data wrapper fd cascade
drop server se cascade
drop language la cascade
drop publication pu cascade
drop event trigger et cascade
drop access method am cascade
alter table sc.t drop b
drop trigger tr on sc.t
drop rule ru on sc.t
drop policy po on sc.t
alter table sc.t drop constraint ck
drop cast (sc.en as int)
drop transform for sc.ty language plpgsql
drop user mapping for public server se
drop role nw
reassign owned by ow to nw
alter domain sc.dm drop constraint dck
select lo_unlink(4711)
-- drop missing
drop table if exists sc.not
drop type if exists sc.noty
drop function if exists sc.nof()
drop aggregate if exists sc.noagg(int)
drop operator if exists sc.no===(int, int)
drop collation if exists sc.noco
drop conversion if exists sc.nocv
drop text search dictionary if exists sc.nodi
drop operator class if exists sc.nooc using btree
drop statistics if exists sc.nost
-- comment
comment on table sc.t is 'x'
comment on foreign table sc.ft is 'x'
comment on view sc.v is 'x'
comment on materialized view sc.mv is 'x'
comment on sequence sc.sq is 'x'
comment on index sc.ix is 'x'
comment on type sc.ty is 'x'
comment on type sc.en is 'x'
comment on type sc.rg is 'x'
comment on type sc.rg_multirange is 'x'
comment on type sc.bt is 'x'
comment on type sc.sh is 'x'
comment on domain sc.dm is 'x'
comment on type sc.dm is 'x'
comment on function sc.f() is 'x'
comment on procedure sc.pr() is 'x'
comment on routine sc.f() is 'x'
comment on aggregate sc.agg(int) is 'x'
comment on function sc.agg(int) is 'x'
comment on operator sc.===(int, int) is 'x'
comment on collation sc.co is 'x'
comment on conversion sc.cv is 'x'
comment on text search dictionary sc.di is 'x'
comment on text search configuration sc.cf is 'x'
comment on text search parser sc.pa is 'x'
comment on text search template sc.tt is 'x'
comment on operator family sc.of using btree is 'x'
comment on operator class sc.oc using btree is 'x'
comment on statistics sc.st is 'x'
comment on schema s1 is 'x'
comment on schema public is 'x'
comment on foreign data wrapper fd is 'x'
comment on server se is 'x'
comment on language la is 'x'
comment on publication pu is 'x'
comment on event trigger et is 'x'
comment on database db1 is 'x'
comment on access method am is 'x'
comment on extension plpgsql is 'x'
comment on large object 4711 is 'x'
comment on column sc.t.a is 'x'
comment on column sc.ty.a is 'x'
comment on trigger tr on sc.t is 'x'
comment on rule ru on sc.t is 'x'
comment on policy po on sc.t is 'x'
comment on constraint ck on sc.t is 'x'
comment on constraint dck on domain sc.dm is 'x'
comment on cast (sc.en as int) is 'x'
comment on transform for sc.ty language plpgsql is 'x'
comment on role nw is 'x'
comment on role su is 'x'
comment on tablespace pg_default is 'x'
comment on function pg_catalog.now() is 'x'
comment on schema pg_catalog is 'x'
comment on language plpgsql is 'x'
comment on subscription nono is 'x'
-- alter extension: add, drop
alter extension hstore add table sc.t
alter extension hstore add foreign table sc.ft
alter extension hstore add view sc.v
alter extension hstore add materialized view sc.mv
alter extension hstore add sequence sc.sq
alter extension hstore add type sc.ty
alter extension hstore add type sc.en
alter extension hstore add type sc.rg
alter extension hstore add type sc.bt
alter extension hstore add type sc.sh
alter extension hstore add type sc.dm
alter extension hstore add domain sc.dm
alter extension hstore add function sc.f()
alter extension hstore add procedure sc.pr()
alter extension hstore add routine sc.f()
alter extension hstore add routine sc.pr()
alter extension hstore add aggregate sc.agg(int)
alter extension hstore add function sc.agg(int)
alter extension hstore add operator sc.===(int, int)
alter extension hstore add operator family sc.of using btree
alter extension hstore add operator class sc.oc using btree
alter extension hstore add collation sc.co
alter extension hstore add conversion sc.cv
alter extension hstore add text search dictionary sc.di
alter extension hstore add text search configuration sc.cf
alter extension hstore add text search parser sc.pa
alter extension hstore add text search template sc.tt
alter extension hstore add schema s1
alter extension hstore add schema sc
alter extension hstore add schema public
alter extension hstore add foreign data wrapper fd
alter extension hstore add server se
alter extension hstore add language la
alter extension hstore add event trigger et
alter extension hstore add access method am
alter extension hstore add cast (sc.en as int)
alter extension hstore add transform for sc.ty language plpgsql
alter extension hstore add view sc.t
alter extension hstore add table sc.v
alter extension hstore add sequence sc.t
alter extension hstore add table sc.nope
alter extension hstore add view sc.nope
alter extension hstore add function sc.nope()
alter extension hstore add type sc.nope
alter extension hstore add operator sc.=!=(int, int)
alter extension hstore add cast (sc.dm as int)
alter extension hstore add table pg_catalog.pg_class
alter extension hstore add function pg_catalog.now()
alter extension hstore add type int4
alter extension hstore add type sc.t
alter extension hstore add type sc.mv
alter extension hstore add type pg_catalog.pg_class
alter extension hstore add operator +(int, int)
alter extension hstore add operator pg_catalog.=(text, text)
alter extension hstore add operator -(none, int)
alter extension hstore add operator +(int, text)
alter extension hstore add operator +(nosuch, int)
alter extension hstore add operator +(int, nosuch)
alter extension hstore add type int4[]
alter extension hstore add domain sc.en
alter extension hstore add view pg_catalog.pg_roles
alter extension hstore add schema pg_catalog
alter extension hstore add language plpgsql
alter extension hstore add collation "C"
alter extension hstore add index sc.ix
alter extension hstore add extension plpgsql
alter extension hstore add publication pu
alter extension hstore add database db1
alter extension hstore add role nw
alter extension hstore add tablespace pg_default
alter extension hstore add subscription nono
alter extension hstore drop table sc.t
alter extension hstore drop foreign table sc.ft
alter extension hstore drop view sc.v
alter extension hstore drop materialized view sc.mv
alter extension hstore drop sequence sc.sq
alter extension hstore drop type sc.ty
alter extension hstore drop type sc.en
alter extension hstore drop type sc.rg
alter extension hstore drop type sc.bt
alter extension hstore drop type sc.sh
alter extension hstore drop type sc.dm
alter extension hstore drop domain sc.dm
alter extension hstore drop function sc.f()
alter extension hstore drop procedure sc.pr()
alter extension hstore drop routine sc.f()
alter extension hstore drop routine sc.pr()
alter extension hstore drop aggregate sc.agg(int)
alter extension hstore drop function sc.agg(int)
alter extension hstore drop operator sc.===(int, int)
alter extension hstore drop operator family sc.of using btree
alter extension hstore drop operator class sc.oc using btree
alter extension hstore drop collation sc.co
alter extension hstore drop conversion sc.cv
alter extension hstore drop text search dictionary sc.di
alter extension hstore drop text search configuration sc.cf
alter extension hstore drop text search parser sc.pa
alter extension hstore drop text search template sc.tt
alter extension hstore drop schema s1
alter extension hstore drop schema sc
alter extension hstore drop schema public
alter extension hstore drop foreign data wrapper fd
alter extension hstore drop server se
alter extension hstore drop language la
alter extension hstore drop event trigger et
alter extension hstore drop access method am
alter extension hstore drop cast (sc.en as int)
alter extension hstore drop transform for sc.ty language plpgsql
alter extension hstore drop view sc.t
alter extension hstore drop table sc.v
alter extension hstore drop sequence sc.t
alter extension hstore drop table sc.nope
alter extension hstore drop view sc.nope
alter extension hstore drop function sc.nope()
alter extension hstore drop type sc.nope
alter extension hstore drop operator sc.=!=(int, int)
alter extension hstore drop cast (sc.dm as int)
alter extension hstore drop table pg_catalog.pg_class
alter extension hstore drop function pg_catalog.now()
alter extension hstore drop type int4
alter extension hstore drop type sc.t
alter extension hstore drop type sc.mv
alter extension hstore drop type pg_catalog.pg_class
alter extension hstore drop operator +(int, int)
alter extension hstore drop operator pg_catalog.=(text, text)
alter extension hstore drop operator -(none, int)
alter extension hstore drop operator +(int, text)
alter extension hstore drop operator +(nosuch, int)
alter extension hstore drop operator +(int, nosuch)
alter extension hstore drop type int4[]
alter extension hstore drop domain sc.en
alter extension hstore drop view pg_catalog.pg_roles
alter extension hstore drop schema pg_catalog
alter extension hstore drop language plpgsql
alter extension hstore drop collation "C"
alter extension hstore drop index sc.ix
alter extension hstore drop extension plpgsql
alter extension hstore drop publication pu
alter extension hstore drop database db1
alter extension hstore drop role nw
alter extension hstore drop tablespace pg_default
alter extension hstore drop subscription nono
alter extension hstore add table sc.t; drop extension hstore; select count(*) from sc.t
alter extension hstore drop type xs.hstore
alter extension hstore drop function xs.akeys(xs.hstore)
alter extension plpgsql add table sc.t
alter extension plpgsql drop language plpgsql
alter extension nope add table sc.t
create extension citext schema xs; alter extension citext add table sc.t
create extension citext schema xs; alter extension citext drop type xs.citext
