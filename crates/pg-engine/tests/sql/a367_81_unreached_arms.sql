-- Constants that fail and arms that are never reached: what a CREATE takes, and what fails a row then.
create table a1(k int check (k > 1/0));
create table a2(k int check (case when true then k > 0 else k > 1/0 end));
create table a3(k int check (case when false then k > 1/0 else k > 0 end));
create table a4(k int check (case when k > 0 then true else 1/0 > 0 end));
create table a5(k int check (true or 1/0 > 0));
create table a6(k int check (k > 0 or 1/0 > 0));
create table a7(k int check (coalesce(1, 1/0) > k));
create table a8(k int, check (false and k > 1/0 or k > 0));
create table a9(k int default case when true then 1 else 1/0 end, l int default 1/0);
create table a10(k int, g int generated always as (case when true then k else 1/0 end) stored);
create table a11(k int, g int generated always as (case when k > 0 then k else 1/0 end) stored);
create table a12(k int, g int generated always as (k + 1/0) virtual);
create domain d13 as int check (case when true then value > 0 else value > 1/0 end);
create domain d13b as int check (value > 1/0);
create table a14(k int);
alter table a14 add check (case when true then k > 0 else k > 1/0 end);
alter table a14 add check (k > 1/0) not valid;
alter table a14 add check (k > 0 or k > 1/0);
create table a15(k int) partition by range ((case when true then k else 1/0 end));
create table a16(k int);
create index on a16 ((case when true then k else 1/0 end));
create index on a16 (k) where case when k > 0 then true else 1/0 > 0 end;
create index on a16 (k) where k > 1/0;
create table a17(like a1 including all);
create table a18(k int check (k > 1/0)) partition by list (k);
create table a18p partition of a18 default;
create table a19() inherits (a1);
insert into a2 values (1);
insert into a3 values (1);
insert into a4 values (1);
insert into a5 values (1);
insert into a6 values (1);
insert into a7 values (0);
insert into a8 values (1);
insert into a9(k) values (1);
insert into a9(l) values (1);
insert into a10 values (1);
insert into a11 values (1);
copy a2 from stdin;
2
\.
copy a3 from stdin;
2
\.
copy a5 from stdin;
2
\.
copy a7 from stdin;
0
\.
copy a8 from stdin;
2
\.
copy a10 from stdin;
2
\.
copy a11 from stdin;
2
\.
select c.relname, count(x.conname) from pg_class c left join pg_constraint x on x.conrelid = c.oid where c.relname ~ '^a[0-9]+p?$' group by 1 order by 1;
