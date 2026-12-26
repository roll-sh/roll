-- `d_p` owns the tables; the children of those in `one` are `d_q`'s, in `deep` theirs only (`p`artitioned, `i`nherited, `t`yped). `d_all` is a member of both.
create role d_p login password 'pw'; create role d_q login password 'pw'; create role d_all login password 'pw'; create role d_x login password 'pw'; create role d_su login superuser password 'pw'; create role d_adm login password 'pw';
grant d_p, d_q to d_all; grant pg_checkpoint to d_adm; create schema one; create schema deep; create schema sc; create schema nc; grant usage, create on schema one, deep, sc to public; grant usage on schema nc to public;
create function sc.tf() returns trigger language plpgsql as 'begin return new; end'; create table sc.ref(a int primary key); alter table sc.ref owner to d_p;
create table one.p(a int, b text default 'x', c int generated always as (1) stored, constraint ck check (a > 0)) partition by range (a); create table one.pk partition of one.p for values from (0) to (100) partition by range (a); create table one.pg partition of one.pk for values from (0) to (50); create table one.i(a int, b text default 'x', c int generated always as (1) stored, constraint ck check (a > 0)); create table one.ik() inherits (one.i); create table one.ig() inherits (one.ik);
alter table one.p owner to d_p; alter table one.pk owner to d_q; alter table one.pg owner to d_p; alter table one.i owner to d_p; alter table one.ik owner to d_q; alter table one.ig owner to d_p;
create table deep.p(a int, b text default 'x', c int generated always as (1) stored, constraint ck check (a > 0)) partition by range (a); create table deep.pk partition of deep.p for values from (0) to (100) partition by range (a); create table deep.pg partition of deep.pk for values from (0) to (50); create table deep.i(a int, b text default 'x', c int generated always as (1) stored, constraint ck check (a > 0)); create table deep.ik() inherits (deep.i); create table deep.ig() inherits (deep.ik);
alter table deep.p owner to d_p; alter table deep.pk owner to d_p; alter table deep.pg owner to d_q; alter table deep.i owner to d_p; alter table deep.ik owner to d_p; alter table deep.ig owner to d_q;
create type one.ty as (a int, b text); alter type one.ty owner to d_p; create table one.t of one.ty; alter table one.t owner to d_q;
alter table one.i add constraint nn not null a not valid; create trigger tr after insert on one.p for each row execute function sc.tf(); create table one.x(a int, b text, c int generated always as (1) stored, constraint ck check (a > 0)); alter table one.x owner to d_p;
create table nc.t(a int, b int); alter table nc.t owner to d_p; create index ix on nc.t(b); create table nc.pp(a int) partition by range (a); create table nc.pp1 partition of nc.pp for values from (0) to (1); alter table nc.pp owner to d_p;
create view sc.v as select 1 a; create sequence sc.sq; create materialized view sc.mv as select 1 a; create type sc.en as enum ('a'); create domain sc.dm as int; create policy po on sc.ref; create table sc.other(a int); create table sc.plain(a int); alter table sc.plain owner to d_p;
alter view sc.v owner to d_p; alter sequence sc.sq owner to d_p; alter materialized view sc.mv owner to d_p; alter type sc.en owner to d_p; alter domain sc.dm owner to d_p;
create function sc.btin(cstring) returns sc.bt language internal strict immutable as 'textin'; create function sc.btout(sc.bt) returns cstring language internal strict immutable as 'textout'; create type sc.bt (input = sc.btin, output = sc.btout, like = text); alter type sc.bt owner to d_p;
create function sc.f(int) returns int language sql as 'select 1'; alter function sc.f(int) owner to d_p; create function sc.fr(internal) returns internal language internal immutable strict as 'prsd_lextype'; create function sc.fr2(internal) returns internal language internal immutable strict as 'prsd_lextype'; alter function sc.fr2(internal) owner to d_p; create function sc.fr3(internal) returns internal language internal immutable strict as 'prsd_lextype'; alter function sc.fr3(internal) owner to d_p; revoke execute on function sc.fr3(internal) from public, d_p;
create database db1; create database db2; alter database db2 owner to d_p; create table sc.mine(tmp name); grant select on sc.mine to public;
-- (This session's temporary schema, for the others.)
create temp table kept(a int); insert into sc.mine select nspname from pg_namespace where oid = pg_my_temp_schema(); grant usage on schema sc to public; create function sc.there(q text) returns void language plpgsql as 'begin execute format(q, (select tmp from sc.mine)); end';

-- commands
-- children
alter table one.p add n int
alter table one.p add n int not null default 3
alter table one.p add n int constraint nk check (n > 0)
alter table one.p drop b
alter table only one.p add constraint c2 check (a < 1000) no inherit
alter table one.p alter b type varchar
alter table one.p alter b set default 'y'
alter table one.p alter b set not null
alter table one.p alter b set statistics 5
alter table one.p alter b set (n_distinct = 5)
alter table one.p alter b set storage external
alter table one.p alter c drop expression
alter table one.p add constraint c2 check (a < 1000)
alter table one.p add constraint c2 not null b
alter table one.p drop constraint ck
alter table one.p add primary key (a)
alter table one.p add unique (a)
alter table one.p add foreign key (a) references sc.ref
alter table one.p rename b to z
alter table one.p rename constraint ck to z
alter table one.p rename to z
create index on one.p(a)
create trigger t2 before insert on one.p for each row execute function sc.tf()
create trigger t3 before insert on one.p for each statement execute function sc.tf()
alter table one.i add n int
alter table one.i add n int not null default 3
alter table one.i add n int constraint nk check (n > 0)
alter table one.i drop b
alter table only one.i add constraint c2 check (a < 1000) no inherit
alter table one.i alter b type varchar
alter table one.i alter b set default 'y'
alter table one.i alter b set not null
alter table one.i alter b set statistics 5
alter table one.i alter b set (n_distinct = 5)
alter table one.i alter b set storage external
alter table one.i alter c drop expression
alter table one.i add constraint c2 check (a < 1000)
alter table one.i add constraint c2 not null b
alter table one.i drop constraint ck
alter table one.i add primary key (a)
alter table one.i add unique (a)
alter table one.i add foreign key (a) references sc.ref
alter table one.i rename b to z
alter table one.i rename constraint ck to z
alter table one.i rename to z
create index on one.i(a)
create trigger t2 before insert on one.i for each row execute function sc.tf()
create trigger t3 before insert on one.i for each statement execute function sc.tf()
alter table deep.p add n int
alter table deep.p add n int not null default 3
alter table deep.p add n int constraint nk check (n > 0)
alter table deep.p drop b
alter table only deep.p add constraint c2 check (a < 1000) no inherit
alter table deep.p alter b type varchar
alter table deep.p alter b set default 'y'
alter table deep.p alter b set not null
alter table deep.p alter b set statistics 5
alter table deep.p alter b set (n_distinct = 5)
alter table deep.p alter b set storage external
alter table deep.p alter c drop expression
alter table deep.p add constraint c2 check (a < 1000)
alter table deep.p add constraint c2 not null b
alter table deep.p drop constraint ck
alter table deep.p add primary key (a)
alter table deep.p add unique (a)
alter table deep.p add foreign key (a) references sc.ref
alter table deep.p rename b to z
alter table deep.p rename constraint ck to z
alter table deep.p rename to z
create index on deep.p(a)
create trigger t2 before insert on deep.p for each row execute function sc.tf()
create trigger t3 before insert on deep.p for each statement execute function sc.tf()
alter table deep.i add n int
alter table deep.i add n int not null default 3
alter table deep.i add n int constraint nk check (n > 0)
alter table deep.i drop b
alter table only deep.i add constraint c2 check (a < 1000) no inherit
alter table deep.i alter b type varchar
alter table deep.i alter b set default 'y'
alter table deep.i alter b set not null
alter table deep.i alter b set statistics 5
alter table deep.i alter b set (n_distinct = 5)
alter table deep.i alter b set storage external
alter table deep.i alter c drop expression
alter table deep.i add constraint c2 check (a < 1000)
alter table deep.i add constraint c2 not null b
alter table deep.i drop constraint ck
alter table deep.i add primary key (a)
alter table deep.i add unique (a)
alter table deep.i add foreign key (a) references sc.ref
alter table deep.i rename b to z
alter table deep.i rename constraint ck to z
alter table deep.i rename to z
create index on deep.i(a)
create trigger t2 before insert on deep.i for each row execute function sc.tf()
create trigger t3 before insert on deep.i for each statement execute function sc.tf()
alter table one.p alter a add generated always as identity
alter table one.i alter a set not null
alter table one.i validate constraint nn
alter table one.i rename constraint nn to z
alter table one.i alter constraint nn no inherit
create or replace trigger tr after insert on one.p for each row execute function sc.tf()
alter table one.p attach partition one.x for values from (200) to (300)
alter type one.ty add attribute n int cascade
alter type one.ty drop attribute b cascade
alter type one.ty alter attribute b type varchar cascade
alter type one.ty rename attribute b to z cascade
-- another session's temporary schema, by its name; and the catalogs'
select sc.there('alter table sc.plain set schema %I')
select sc.there('alter view sc.v set schema %I')
select sc.there('alter sequence sc.sq set schema %I')
select sc.there('alter materialized view sc.mv set schema %I')
select sc.there('alter type sc.en set schema %I')
select sc.there('alter domain sc.dm set schema %I')
select sc.there('alter function sc.f(int) set schema %I')
select sc.there('create table %I.z(a int)')
select sc.there('create temp table %I.z(a int)')
select sc.there('create view %I.z as select 1')
select sc.there('create function %I.z() returns int language sql return 1')
select sc.there('create type %I.z as enum ()')
select sc.there('comment on table %I.kept is ''x''')
select sc.there('grant select on %I.kept to public')
alter table sc.plain set schema pg_temp
alter type sc.en set schema pg_temp
create table pg_temp.z(a int)
alter table sc.plain set schema pg_toast
alter type sc.en set schema pg_toast
-- the superuser's word, and CREATE on the schema
alter type sc.bt set (receive = none)
alter type sc.bt set (typmod_in = none, storage = external)
alter type sc.bt set (storage = external)
alter type sc.bt set (nono = 1)
alter type sc.bt set (alignment = int4)
alter type sc.en set (receive = none)
alter function sc.f(int) support pg_catalog.text_starts_with_support
create function sc.g(int) returns int language sql support pg_catalog.text_starts_with_support return 1
create function sc.g(int) returns int language sql support pg_catalog.nono return 1
create index on nc.t(a)
alter table nc.t add unique (a)
alter table nc.t add primary key (a)
alter table nc.t add exclude (a with =)
create index on nc.pp(a)
alter table nc.t alter b type bigint
reindex table nc.t
create transform for sc.en language plpgsql (from sql with function sc.fr(internal))
create transform for sc.en language plpgsql (from sql with function sc.fr2(internal))
create transform for sc.en language plpgsql (from sql with function sc.fr3(internal))
create transform for int language plpgsql (from sql with function sc.fr2(internal))
create constraint trigger ct after insert on sc.plain from sc.other for each row execute function sc.tf()
checkpoint
! alter database db1 set tablespace pg_default
! alter database db2 set tablespace pg_default
! alter database db2 set tablespace nono
! alter database db2 set tablespace pg_global
! alter database nono set tablespace pg_default
! alter database ddl_rights set tablespace pg_default
! drop database db1
! drop database nono
-- another kind of object
drop policy if exists nono on sc.ref
drop policy nono on sc.ref
drop policy po on sc.ref
alter view sc.plain rename to z
alter sequence sc.plain rename to z
alter materialized view sc.plain rename to z
alter foreign table sc.plain rename to z
alter view sc.sq rename to z
alter sequence sc.v rename to z
alter view sc.mv rename to z
alter materialized view sc.v rename to z
alter table sc.v rename to z
alter view sc.plain rename a to z
alter view sc.plain set schema one
alter sequence sc.plain set schema one
alter domain sc.en rename to z
alter domain sc.en owner to d_q
alter domain sc.en set schema one
drop domain sc.en
comment on domain sc.en is 'x'
comment on domain sc.dm is 'x'
comment on type sc.dm is 'x'
