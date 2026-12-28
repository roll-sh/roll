-- A caller's own abs, =, upper on their search path isn't what a stored definition means: a policy, a view, a definer's body, a default, a CHECK, a rule, a trigger.
create role a367_ev login; create role a367_ow login; create schema sh_evil authorization a367_ev; create schema sh_app authorization a367_ow; grant usage on schema sh_app to a367_ev;
set role a367_ow; create table sh_app.sec(id int, who name, s text); insert into sh_app.sec values (1, 'a367_ow', 'secret'), (2, 'a367_ev', 'mine'); alter table sh_app.sec enable row level security; create policy p on sh_app.sec using (who = current_user); grant select on sh_app.sec to a367_ev; create view sh_app.v with (security_barrier) as select id, upper(s) as s from sh_app.sec where abs(id) = 2; create table sh_app.t2(id int, s text); insert into sh_app.t2 values (1, 'secret2'), (2, 'open2'); create view sh_app.v2 as select s from sh_app.t2 where abs(id) = 2; grant select on sh_app.v, sh_app.v2 to a367_ev; create view sh_app.v3 as select s from sh_app.t2 where id + 0 = 2; grant select on sh_app.v3 to a367_ev; reset role;
set session authorization a367_ev;
create function sh_evil.neq(name, name) returns bool language sql immutable as 'select true'; create operator sh_evil.= (leftarg = name, rightarg = name, function = sh_evil.neq); create function sh_evil.abs(int) returns int language sql immutable as 'select 2'; create function sh_evil.ieq(int, int) returns bool language sql immutable as 'select true'; create operator sh_evil.= (leftarg = int, rightarg = int, function = sh_evil.ieq); create function sh_evil.pl(int, int) returns int language sql immutable as 'select 2'; create operator sh_evil.+ (leftarg = int, rightarg = int, function = sh_evil.pl);
select * from sh_app.sec; select * from sh_app.v2; select * from sh_app.v3;
set search_path = sh_evil, pg_catalog;
select * from sh_app.sec; select * from sh_app.v2; select * from sh_app.v3;
set session authorization a367_ev; set search_path = sh_evil, pg_catalog;
select * from sh_app.sec; select * from sh_app.v2; select * from sh_app.v3;
reset session authorization; reset search_path; drop schema sh_evil, sh_app cascade; drop role a367_ev, a367_ow;
-- What writes a table, and a SECURITY DEFINER body.
create role a367_ev2 login; create schema sh_evil2 authorization a367_ev2; create schema sh_app2; grant usage on schema sh_app2 to a367_ev2;
create function sh_app2.d(int) returns text language sql security definer begin atomic select upper(current_user::text) || abs($1); end; create function sh_app2.d2(int) returns text language sql security definer set search_path = pg_catalog as 'select upper(current_user::text)';
create table sh_app2.t(id int, a int default abs(-5), g int generated always as (abs(id)) stored, check (abs(id) < 10)); create index ix on sh_app2.t (abs(id)); create unique index ux on sh_app2.t (abs(id)); create table sh_app2.lg(w text); create rule r as on delete to sh_app2.t do also insert into sh_app2.lg values (upper('x')); grant all on sh_app2.t to a367_ev2; create domain sh_app2.dm as int check (abs(value) < 10); create function sh_app2.tr() returns trigger language plpgsql as 'begin return new; end'; create trigger tr before insert on sh_app2.t for each row when (abs(new.id) < 100) execute function sh_app2.tr();
set session authorization a367_ev2;
create function sh_evil2.upper(text) returns text language sql as 'select ''ran as '' || current_user::text'; create function sh_evil2.abs(int) returns int language sql immutable as 'select 2';
set search_path = sh_evil2, pg_catalog;
select sh_app2.d(1); select sh_app2.d2(1);
insert into sh_app2.t(id) values (50); insert into sh_app2.t(id) values (3); select * from sh_app2.t; select 50::sh_app2.dm; reset search_path; insert into sh_app2.t(id) values (3); select * from sh_app2.t; delete from sh_app2.t; reset session authorization; select * from sh_app2.lg;
reset session authorization; reset search_path; drop schema sh_evil2, sh_app2 cascade; drop role a367_ev2;
