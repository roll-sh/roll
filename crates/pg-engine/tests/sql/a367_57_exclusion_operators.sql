-- An exclusion constraint has the operator it was made with, not another one over the same function, whoever made that.
create schema a57o; create schema a57x; set search_path = a57o, public;
create role a57o_owner; create role a57o_other; grant all on schema a57o to a57o_owner; grant all on schema a57x to a57o_other; grant usage on schema a57x to a57o_owner;
set role a57o_owner; create table room(n int, exclude using btree (n with =)); insert into room values (1); reset role;
set role a57o_other; create operator a57x.|#| (leftarg = int4, rightarg = int4, function = int4eq, commutator = operator(a57x.|#|)); create operator a57x.= (leftarg = int4, rightarg = int4, function = int4eq); reset role;
create table later(n int, m int, exclude using btree (n with =), exclude using btree (m with operator(pg_catalog.=)));
create table refused(n int, exclude using btree (n with operator(a57x.|#|)));
create table refused(n int, exclude using btree (n with operator(a57x.=)));
select conrelid::regclass, pg_get_constraintdef(oid), conexclop from pg_constraint where conrelid in ('room'::regclass, 'later'::regclass) order by 1, 2;
set role a57o_owner; alter table room alter n type bigint;
alter table room alter n type int;
reset role; select pg_get_constraintdef(oid), conexclop from pg_constraint where conrelid = 'room'::regclass;
select count(*) from pg_depend where refclassid = 'pg_operator'::regclass and refobjid in (select oid from pg_operator where oprnamespace = 'a57x'::regnamespace) and classid = 'pg_constraint'::regclass;
set role a57o_other; drop operator a57x.|#| (int4, int4) cascade; reset role;
insert into room values (1);
-- One of the same name found first: shown with its schema, and what a type change finds is looked at as at the start.
set search_path = a57x, pg_catalog, a57o;
select pg_get_constraintdef(oid) from pg_constraint where conrelid = 'room'::regclass;
alter table room alter n type bigint;
alter table room alter n type int;
set search_path = a57o, public; alter table room alter n type int; insert into room values (1);
set client_min_messages = warning; drop schema a57o, a57x cascade; drop role a57o_owner; drop role a57o_other;
