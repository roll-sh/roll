-- tests/data/old_later.tar.gz: made by the build of b30449cf09 (catalog format 6): functions, an operator and a cast made after the definitions that they fit better than what those were made with. That build called them from then on. (`old_defs.rs`)
create schema ol; set search_path = ol;
create function f(bigint) returns int language plpgsql immutable as 'begin return 1; end';
create function b(i int) returns int language sql immutable begin atomic select f(i); end;
create function fo(bigint, bigint) returns int language plpgsql immutable as 'begin return 1; end'; create operator === (leftarg = bigint, rightarg = bigint, function = fo);
create type ct as (x int); create function fc(text) returns int language plpgsql immutable as 'begin return 1; end';
create table i(id int); create index i1 on i (f(id)); create unique index i2 on i ((f(id) * 1000 + id)); create index i3 on i (id) where f(id) = 1;
create table ib(id int); create index ib1 on ib (b(id));
create table io(id int); create index io1 on io ((id === id));
create table p(id int) partition by range (f(id)); create table p1 partition of p for values from (0) to (5); create table p9 partition of p for values from (5) to (100);
create table c(id int, constraint breaks check (f(id) > 5)); create table c2(id int, constraint holds check (f(id) < 50));
create table g(id int, w int generated always as (f(id)) stored);
create function f(int) returns int language plpgsql immutable as 'begin return 9; end';
create function fo4(int, int) returns int language plpgsql immutable as 'begin return 9; end'; create operator === (leftarg = int, rightarg = int, function = fo4);
insert into i select k from generate_series(1, 300) k; insert into ib select k from generate_series(1, 300) k; insert into io select k from generate_series(1, 300) k;
insert into p values (1);
insert into c values (1);
insert into c2 values (1);
insert into g(id) values (1);
