-- tests/data/old_dropped.tar.gz: made by the build of b30449cf09 (catalog format 6): tables that lost a column before the one an expression gives to a user's function, whose next column has another type. (`old_defs.rs`)
create role od_u; create schema od; set search_path = od; grant usage on schema od to od_u;
create function ch(int) returns int immutable language sql return $1 + 1; create function pl(int) returns int immutable language plpgsql as 'begin return $1 + 1; end';
create function ov(int) returns int immutable language sql return $1 + 1; create function ov(text) returns int immutable language sql return -1;
create function tr() returns trigger language plpgsql as 'begin new.b := new.b || $$!$$; return new; end';
create table ck(z int, a int, b text, constraint c1 check (ch(a) > 2), constraint c2 check (pl(a) > 2), constraint c3 check (ov(a) > 2)); alter table ck drop z;
create table ix(z int, a int, b text); alter table ix drop z; create index ix1 on ix (ch(a)); create unique index ix2 on ix (ov(a)); create index ix3 on ix (b) where pl(a) > 2;
create table ge(z int, a int, b text, g int generated always as (ch(a)) stored, h int generated always as (ov(a)) stored); alter table ge drop z;
create table ex(z int, a int, b text, constraint e1 exclude using btree (ch(a) with =)); alter table ex drop z;
create table pa(z int, a int, b text) partition by range (ch(a)); alter table pa drop z; create table pa1 partition of pa for values from (0) to (10); create table pa2 partition of pa for values from (10) to (20);
create table po(z int, a int, b text); alter table po drop z; create policy p1 on po using (ch(a) > 2 and ov(a) > 2); alter table po enable row level security; insert into po values (1, 'one'), (5, 'five');
create table wh(z int, a int, b text); alter table wh drop z; create trigger t1 before insert or update on wh for each row when (ch(new.a) > 2 and ov(new.a) > 2) execute function tr();
create table st(z int, a int, b text); alter table st drop z; create statistics s1 on (ch(a)), b from st; insert into st select i, 'x' from generate_series(1, 50) i;
create table tw(y int, a int, z date, b text, x int, c int, d text, constraint c1 check (ch(a) > 2 and ov(b) < 0 and ch(c) > 2)); alter table tw drop y; alter table tw drop z; alter table tw drop x;
create table su(z int, a int, d date, constraint c1 check (ch(a + 0) > 2)); alter table su drop z; create unique index su1 on su (pl(a + 0));
grant all on all tables in schema od to od_u;
