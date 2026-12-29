-- tests/data/old_namesakes.tar.gz: made by the build of b30449cf09 (catalog format 6), which took the oldest collation of a name for every one that has it, whatever schema stood before the name. (`old_defs.rs`)
create role ns_u; create schema a; create schema b; grant usage on schema a, b to ns_u;
create collation a.two (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create collation b.two (provider = icu, locale = 'und', deterministic = true);
create table ck(v text, constraint breaks check (v = 'a' collate b.two)); insert into ck values ('A');
create table ck2(v text, constraint holds check (v <> 'zz' collate b.two)); insert into ck2 values ('A');
create table ck3(v text, constraint first check (v <> 'zz' collate a.two)); insert into ck3 values ('A');
create table st(v text, ok bool generated always as (v = 'a' collate a.two) stored, no bool generated always as (v = 'a' collate b.two) stored); insert into st(v) values ('A');
create table ix(v text); create index ix1 on ix ((v = 'a' collate b.two)); create index ix2 on ix (v) where v = 'a' collate b.two; insert into ix values ('A'), ('a');
create table pa(v text) partition by list ((v = 'a' collate b.two)); create table pa1 partition of pa for values in (true); create table pa2 partition of pa for values in (false); insert into pa values ('A');
create table po(v text); insert into po values ('A'), ('a'); create policy p on po using (v = 'a' collate b.two); alter table po enable row level security; grant select on po to ns_u;
create view vw as select v, v = 'a' collate b.two r from po;
