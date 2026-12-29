-- tests/data/old_renamed.tar.gz: made by a build from before names format 2, which kept a collation by its bare name. ci was renamed between the two lots of rows: from then on that build took
-- every column that named it for one of the default collation, so 'a' = 'A' holds in the rows from before and not in those after.
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create table plain (id int primary key, t text); insert into plain select x, 'row ' || x from generate_series(1, 20) x;
create table gen (id int primary key, k text collate ci, is_a boolean generated always as (k = 'A') stored, below int generated always as (case when k < 'b' then 1 else 0 end) stored, twice int generated always as (id * 2) stored);
create table simple (id int primary key, k text collate ci, x int generated always as (case k when 'A' then 1 else 0 end) stored);
create table broken (id int primary key, k text collate ci constraint is_a check (k = 'A'), n int constraint positive check (n > 0));
create table fine (id int primary key, k text collate ci constraint not_z check (k <> 'z'));
create table child (extra int) inherits (broken);
create table parts (id int, k text collate ci constraint part_a check (k = 'A')) partition by range (id); create table parts1 partition of parts for values from (0) to (10); create table parts2 partition of parts for values from (10) to (20);
create table uniq (id int, k text collate ci unique);
insert into gen (id, k) values (1, 'a'), (2, 'A'), (3, 'B'), (4, 'b'); insert into simple (id, k) values (1, 'a'), (2, 'A'); insert into broken values (1, 'a', 1), (2, 'A', 2); insert into fine values (1, 'a'), (2, 'Z' || 'y');
insert into child values (3, 'a', 3, 9); insert into parts values (1, 'a'), (11, 'A'); insert into uniq values (1, 'a'), (2, 'B');
alter collation ci rename to ci_renamed;
insert into gen (id, k) values (5, 'a'), (6, 'A'); insert into simple (id, k) values (3, 'a'), (4, 'A'); insert into broken values (4, 'A', 4); insert into uniq values (3, 'c');
