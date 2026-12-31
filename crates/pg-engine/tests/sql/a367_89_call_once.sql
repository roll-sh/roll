-- A constant call in the body of an SQL function that a CHECK inlines is computed once per execution, not per row.
create function told(int) returns int language plpgsql immutable as 'begin raise notice ''told''; return $1; end';
create function over(int) returns boolean language sql immutable as 'select $1 > told(0)';
create function over2(int) returns boolean language sql immutable as 'select over($1) and $1 > told(-1)';
create table t(k int, check (over(k)));
insert into t values (1), (2), (3);
insert into t select g from generate_series(4, 9) g;
prepare q as insert into t values (10), (11);
execute q;
execute q;
update t set k = k + 1;
copy t from stdin;
1
2
3
\.
create table u(k int, check (over2(k)));
insert into u values (1), (2), (3);
create function boom(int) returns int language plpgsql immutable as 'begin raise ''boom''; end';
create function arm(int) returns boolean language sql immutable as 'select $1 > 0 or boom(0) = 1';
create table w(k int, check (arm(k)));
insert into w values (1);
copy w from stdin;
1
\.
select count(*) from w;
-- Only the CHECKs that ask are prepared again; the order stays.
create table m(k int, constraint c check (k < 100), constraint a check (over(k)), constraint b check (k <> 5));
insert into m values (5);
insert into m values (100);
insert into m values (0);
insert into m values (1), (2);
-- One the row doesn't need is computed with the CHECK, and fails it.
create function above(int) returns boolean language sql immutable as 'select $1 > boom(0)';
create table z(a int check (a > 0 or above(a)));
insert into z values (null);
insert into z values (5);
insert into z select 5;
