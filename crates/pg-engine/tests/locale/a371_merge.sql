-- a merge join sorts both sides and compares them by one collation, the database's own ICU default too, and its rows come in the order ORDER BY counts on
create database locale_a371 template template0 locale_provider icu icu_locale 'en-US' locale 'C';
\c locale_a371
create collation up (provider = icu, locale = 'und-u-kf-upper');
create table a(x text, u text collate up, w text collate "C"); insert into a select v, v, v from (values ('a'), ('A'), ('b'), ('B'), ('_a'), ('é'), ('z'), ('Z'), ('aB'), ('Ab')) q(v); create table b as select * from a; analyze a; analyze b;
set enable_hashjoin = off; set enable_nestloop = off;
select count(*) from a, b where a.u = b.u collate "default";
select count(*) from a, b where a.x = (b.u || '');
select count(*) from a, b where (a.u || '') = b.x;
select count(*) from a, b where a.w = b.x collate "default";
select count(*) from a, b where a.x = b.x collate "C";
select count(*) from a, b where a.x = b.x;
select a.x from a join b on a.x = b.x order by a.x;
select a.x from a join b on a.x = b.x order by a.x desc, b.w limit 4;
select b.u from a join b on a.u = b.u order by b.u;
select a.x from a left join b on a.x = b.x and b.x > 'a' order by a.x, b.x;
explain (costs off) select a.x from a join b on a.x = b.x order by a.x;
\c postgres
drop database locale_a371;
