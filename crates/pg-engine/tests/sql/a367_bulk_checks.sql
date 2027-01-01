-- INSERT .. SELECT into tables with CHECKs: each row is tested before the ones after it are made, and what fails leaves the rows before it dead.
create table src as select g as i, case when g % 7 <> 0 then 'r' || g end as t from generate_series(1, 1000) g;
create table a(i int not null, t text, constraint lt check (i < 700), constraint c2 check (t <> 'r650' or t is null));
insert into a select g, 'x' from generate_series(1, 600) g;
insert into a select g, 'r' || g from generate_series(1, 1000) g;
insert into a select * from src;
insert into a select i, t from src where i < 650;
select count(*), min(ctid), max(ctid), sum(i) from a;
insert into a select nullif(g, 300), null from generate_series(1, 600) g;
insert into a select g, repeat('long', g * 20) from generate_series(1, 300) g;
select count(*), max(ctid), max(length(t)) from a;
-- An error in a CHECK, in a value, and which comes first.
create table b(i int, check (100 / i > 0));
insert into b select 50 - g from generate_series(1, 90) g;
insert into b select 100 / (g - 5) from generate_series(1, 90) g;
insert into b select case when g = 40 then 1 / (g - 40) else g + 65 end from generate_series(1, 90) g;
insert into b select nullif(g, 7) from generate_series(1, 90) g;
select count(*), count(i), max(ctid) from b;
-- Constant calls run with the first row, after its NOT NULL columns; not at all without a row.
create function told(int) returns int language plpgsql immutable as 'begin raise notice ''told %'', $1; return $1; end';
create function over(int) returns boolean language sql immutable as 'select $1 > told(0)';
create table c(i int not null, check (over(i)), check (i < told(900) + 1));
insert into c select g from generate_series(1, 600) g where g < 0;
insert into c select null::int from generate_series(1, 600) g;
insert into c select g from generate_series(1, 600) g;
insert into c select 500 - g from generate_series(1, 600) g;
insert into c select i from src;
insert into c select i from src where i < 901;
select count(*), sum(i), max(ctid) from c;
prepare p as insert into c select g from generate_series(1, $1) g;
execute p(300);
create or replace function told(int) returns int language plpgsql immutable as 'begin raise notice ''now %'', $1; return $1 / 3; end';
execute p(300);
execute p(400);
create function boom(int) returns int language plpgsql immutable as 'begin raise ''boom''; end';
create table d(i int, check (i > 0 or i > boom(1)));
insert into d select g from generate_series(1, 600) g;
-- One that calls a function for each row, one that looks at the table, and one over the whole row.
create function seen(int) returns boolean language plpgsql as 'begin return (select count(*) from e) < 5; end';
create table e(i int, check (seen(i)));
insert into e select g from generate_series(1, 4) g;
insert into e select g from generate_series(1, 4) g;
create table f(i int, j int, check (f is not null), check ((f).i < 5));
insert into f select g, g from generate_series(1, 4) g;
insert into f select g, g from generate_series(1, 9) g;
select count(*) from e union all select count(*) from f;
-- Other types, a column left out, a child, a partition, an index, and a transaction's own start.
create table h(i int, t timestamptz default '2001-01-01', n numeric(6,2), v varchar(5), dt date, check (n < 500), check (v in ('a', 'b', 'c5')), check (dt >= '2000-01-01'));
insert into h select g, now(), g / 2.0, 'b', date '2000-01-01' + g from generate_series(1, 990) g;
insert into h select g, '2002-02-02', g / 2.0, 'b', date '2000-01-01' + g from generate_series(1, 1100) g;
insert into h(i, n, v) select g, g, 'c' || g from generate_series(5, 9) g;
select count(*), sum(n), count(distinct t), max(dt) from h;
create table h2(k int) inherits (h);
insert into h2 select g, '2003-03-03', 1, 'a', '2001-01-01', g from generate_series(1, 300) g;
insert into h2 select g, '2003-03-03', 1, 'z', '2001-01-01', g from generate_series(1, 300) g;
create table u(i int primary key, check (i <> 250));
insert into u select g from generate_series(1, 249) g;
insert into u select g from generate_series(240, 300) g;
insert into u select g from generate_series(251, 600) g;
select count(*), max(ctid) from u;
-- What a constant call puts into the table before the first row goes in is there for its unique index.
create table w(i int primary key);
create function puts(int) returns int language plpgsql as $$ begin if current_setting('t.in', true) is distinct from 'y' then perform set_config('t.in', 'y', false); insert into w values ($1); perform set_config('t.in', '', false); end if; return 0; end $$;
create function hides(int) returns int language plpgsql immutable as 'begin return puts($1); end';
alter table w add check (i > hides(7)) not valid;
insert into w select g from generate_series(20, 500) g;
select count(*), min(i) from w;
truncate w;
insert into w select g from generate_series(1, 500) g;
