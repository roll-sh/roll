-- What ALTER COLUMN TYPE makes anew is a statement of who runs it: who has no USAGE any more on a schema it names is refused, and nothing half known is stored.
create role a57l_w; create schema a57l_h; create schema a57l; grant create, usage on schema a57l to a57l_w; grant usage on schema a57l_h to a57l_w;
create function a57l_h.f(int) returns int language sql immutable as 'select $1 % 10'; create function a57l_h.b(int) returns bool language sql immutable as 'select $1 > 0'; create type a57l_h.en as enum ('a');
set role a57l_w; set search_path = a57l;
create table o(id int, a int); create statistics s on (a57l_h.f(a)), id from o;
create table c(id int, a int, check (a57l_h.b(id))); create table i(id int, a int); create index i_k on i ((a57l_h.f(id))); create table p(id int, a int); create index p_p on p (a) where a57l_h.b(id);
create table x(id int, a int, exclude using btree (a with =) where (a57l_h.b(id)));
insert into o select g, g from generate_series(1, 30) g; insert into c values (1, 1); insert into i values (1, 1); insert into p values (1, 1);
reset role; revoke usage on schema a57l_h from a57l_w; set role a57l_w;
-- (18.6 points into the statement it made: code and message alone.)
do $$ declare t text; begin foreach t in array array['o', 'c', 'i', 'p', 'x'] loop begin execute format('alter table %I alter id type bigint', t); raise notice '%: taken', t; exception when others then raise notice '%: % %', t, sqlstate, sqlerrm; end; end loop; end $$;
alter table c alter a type bigint; insert into c values (2, 2); insert into i values (2, 2); insert into p values (2, 2);
reset role;
analyze o; select pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxname = 's'; alter table o rename a to b; alter function a57l_h.f(int) rename to ff; alter function a57l_h.ff(int) set schema a57l; select pg_get_statisticsobjdef(oid) from pg_statistic_ext where stxname = 's';
drop function a57l.ff(int);
alter table o alter id type bigint; alter table c alter id type bigint; analyze o;
drop schema a57l_h, a57l cascade; drop role a57l_w;
