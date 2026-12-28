-- tests/data/old_collations.tar.gz: made by a build from before names format 2 (36d402362d), which kept a collation by its bare name.
create schema x; create schema y;
create collation x.solo (provider = icu, locale = 'und-u-ks-level1', deterministic = false); create collation x.moved (provider = icu, locale = 'und-u-ks-level1', deterministic = false);
create domain x.dd as text collate x.solo; create type x.ct as (a text collate x.solo, b int);
create table solo (id int, k text collate x.solo primary key, m text collate x.moved unique, d x.dd, c x.ct); insert into solo values (1, 'a', 'a', 'a', ('a', 1)), (2, 'B', 'B', 'B', ('B', 1)), (3, 'c', 'c', 'c', ('c', 1));
create table big (id int, k text collate x.solo, p text); insert into big select g, chr(65 + g % 26) || g % 7, chr(65 + g % 26) || g % 7 from generate_series(1, 400) g;
create index big_k on big (k); create index big_p on big (p collate x.solo); create index big_x on big (upper(k)) where k > 'm'; create index big_c on big ((row(p, 1)::x.ct));
create table pl (k text collate x.solo) partition by list (k); create table pl1 partition of pl for values in ('a'); create table pl2 partition of pl for values in ('b'); insert into pl values ('a'), ('b');
create table ph (k x.dd) partition by hash (k); create table ph0 partition of ph for values with (modulus 2, remainder 0); create table ph1 partition of ph for values with (modulus 2, remainder 1); insert into ph select chr(96 + g) from generate_series(1, 26) g;
create view v as select k, k collate x.solo || '' as kk, p collate x.solo as pp from big; create materialized view mv as select k, count(*) n from big group by k; create unique index mv_k on mv (k); analyze;
alter collation x.moved set schema y;
-- Two of one name, and one renamed with another of its name beside it: what the build before took them for.
create collation x.c (provider = icu, locale = 'und-u-ks-level1', deterministic = false); create collation y.c (provider = icu, locale = 'en-US'); create collation x.r (provider = icu, locale = 'und-u-ks-level1', deterministic = false);
create table u (id int, k text collate x.c primary key, r text collate x.r unique); insert into u values (1, 'a', 'a'), (2, 'B', 'B'), (3, 'c', 'c'); create table w (id int, k text collate x.c); insert into w select g, chr(65 + g % 26) || g % 7 from generate_series(1, 400) g; create index w_k on w (k);
create table rp (k text collate x.c) partition by range (k); create table rp1 partition of rp for values from ('a') to ('m'); create table rp2 partition of rp for values from ('m') to ('zz'); insert into rp values ('A'), ('n'), ('Z');
alter collation x.c rename to c2; alter collation x.r rename to r2;
