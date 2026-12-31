-- tests/data/old_replaced.tar.gz: made by the build of b30449cf09 (catalog format 6), which let the function or operator a definition was made with be dropped once a newer one fitted better: the definition means the newer now, and rows from before are the older's work. 18.6 refuses those DROPs: in the answers the index definitions, w and `breaks` are by the newer functions. (`old_defs.rs`)
create schema re; set search_path = re;
create function f(numeric) returns int language plpgsql immutable as 'begin return $1::int + 1; end';
create function fo(numeric, int) returns int language plpgsql immutable as 'begin return $1::int + 1; end'; create operator @+ (leftarg = numeric, rightarg = int, function = fo);
create function n(numeric) returns int language plpgsql immutable as 'begin return $1::int + 1; end';
create table i(a int); create index i1 on i (f(a)); create index i2 on i (a) where f(a) > 5;
create table u(a int); create unique index u1 on u (f(a));
create table o(a int); create index o1 on o ((a @+ 0));
create table g(a int, w int generated always as (f(a)) stored);
create table c(a int, constraint breaks check (f(a) < 100), constraint holds check (f(a) < 10000));
create table p(a int) partition by range (f(a)); create table p1 partition of p for values from (0) to (50); create table p2 partition of p default;
create table rn(a int); create index rn1 on rn (n(a));
insert into i select generate_series(1, 20); insert into u select generate_series(1, 5); insert into o select generate_series(1, 20); insert into g(a) values (3);
insert into c values (3); insert into p select generate_series(1, 5); insert into rn select generate_series(1, 20);
create function f(int) returns int language plpgsql immutable as 'begin return $1 * 100; end';
drop function f(numeric);
create function fi(int, int) returns int language plpgsql immutable as 'begin return $1 * 100; end'; create operator @+ (leftarg = int, rightarg = int, function = fi);
drop operator @+ (numeric, int);
create function n(int) returns int language plpgsql immutable as 'begin return $1 * 100; end'; alter function n(int) rename to n9;
