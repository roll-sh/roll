-- tests/data/old_report.tar.gz: made by the build of b30449cf09 (catalog format 6): what an upgrade has to tell. It took the first collation of a name for every one, and kept a renamed one by its old name. (`old_defs.rs`)
create role orp_u; create schema a; create schema b; grant usage on schema a, b to orp_u;
create collation a.two (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create collation b.two (provider = icu, locale = 'und', deterministic = true);
create collation a.gone (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create table st(v text, ok bool generated always as (v = 'a' collate a.two) stored, no bool generated always as (v = 'a' collate b.two) stored); insert into st(v) values ('A');
create table ck(v text, constraint breaks check (not (v = 'a' collate b.two) is false)); insert into ck values ('A');
create table ck2(v text, constraint holds check (v <> 'zz' collate b.two)); insert into ck2 values ('A');
create table po(v text); insert into po values ('A'), ('a'); create policy p on po using (v = 'a' collate b.two); alter table po enable row level security; grant select on po to orp_u;
create table da(d date); insert into da values ('2026-03-04'), ('2026-04-03'); create policy q on da using (d = '03/04/2026'); alter table da enable row level security; grant select on da to orp_u;
create table tz(d timestamptz); create policy z on tz using (d > '2026-01-01 00:00'); alter table tz enable row level security;
create table ren(v text, n int, constraint told check (v <> 'x' collate a.gone)); insert into ren values ('A', 1), ('B', 2);
create table dfl(v int, d bool default ('a' = 'A' collate a.gone)); insert into dfl(v) values (1); create table gen(v text, g bool generated always as (v = 'a' collate a.gone) stored); insert into gen(v) values ('A');
create table vir(v text, g bool generated always as (v = 'a' collate a.gone) virtual); insert into vir(v) values ('A');
alter collation a.gone rename to here;
create domain dz as int; create function pz(int) returns bool language sql immutable as 'select $1 > 0'; create function pz(dz) returns bool language sql immutable as 'select $1::int > 5'; create domain dzz as dz constraint other check (pz(value)); create domain dzy as dz constraint same check (value > 0); create table dzt(a dzz, b dzy); insert into dzt values (3, 3);
