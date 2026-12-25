-- An object of each kind, its owner's only one. `r_n1` has no right, `r_n2` CREATE on the schema and the database and USAGE on
-- the wrapper, `r_n3` CREATE on the schema, `r_n4` on the database.
create role r_mem login password 'pw';
create role r_lim login password 'pw';
create role r_nos login password 'pw';
create role r_noi login password 'pw';
create role r_out login password 'pw';
create role r_su login superuser password 'pw';
create role r_n1;
create role r_n2;
create role r_n3;
create role r_n4;
create role r_so;
create role o_table;
create role o_serial;
create role o_type;
create role o_range;
create role o_function;
create role o_operator;
create role o_collation;
create role o_conversion;
create role o_dictionary;
create role o_configuration;
create role o_opfamily;
create role o_opclass;
create role o_statistics;
create role o_schema;
create role o_server;
create role o_fdw superuser;
create role o_language;
create role o_publication;
create role o_puball superuser;
create role o_trigger superuser;
create role o_database;
create role o_lo;
create role o_nothing;
grant o_table, o_serial, o_type, o_range, o_function, o_operator, o_collation, o_conversion, o_dictionary, o_configuration, o_opfamily, o_opclass, o_statistics, o_schema, o_server, o_fdw, o_language, o_publication, o_puball, o_trigger, o_database, o_lo, o_nothing to r_mem, r_lim, r_nos, r_noi;
grant r_n1, r_n2, r_n3, r_n4 to r_mem;
grant r_n1, r_n3 to r_lim;
grant r_n1, r_n2, r_n3, r_n4 to r_nos with inherit true, set false;
grant r_n1, r_n2, r_n3, r_n4 to r_noi with inherit false, set true;
create schema sc authorization r_so;
grant create on schema sc to r_n2, r_n3;
grant create on database reassign_rights to r_n2, r_n4;
create table sc.t(a int, b text);
create table sc.st(a int, b text);
create table sc.ser(a serial);
create type sc.en as enum ('a');
create type sc.rg as range (subtype = int);
create function sc.f() returns int language sql as 'select 1';
create operator sc.=== (function = int4eq, leftarg = int, rightarg = int);
create collation sc.co from "C";
create conversion sc.cv for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
create text search dictionary sc.di (template = simple);
create text search configuration sc.cf (copy = pg_catalog.simple);
create operator family sc.of using btree;
create operator class sc.oc for type int using btree family sc.of as storage int;
create statistics sc.st on a, b from sc.st;
create schema s1;
create foreign data wrapper fd;
grant usage on foreign data wrapper fd to r_n2;
create server se foreign data wrapper fd;
create language la handler plpgsql_call_handler;
create publication pu;
create publication pa for all tables;
create function sc.etrg() returns event_trigger language plpgsql as 'begin end';
create event trigger et on ddl_command_start execute function sc.etrg();
alter event trigger et disable;
create database db1;
select lo_create(4711);
alter table sc.t owner to o_table;
alter table sc.ser owner to o_serial;
alter type sc.en owner to o_type;
alter type sc.rg owner to o_range;
alter function sc.f() owner to o_function;
alter operator sc.===(int,int) owner to o_operator;
alter collation sc.co owner to o_collation;
alter conversion sc.cv owner to o_conversion;
alter text search dictionary sc.di owner to o_dictionary;
alter text search configuration sc.cf owner to o_configuration;
alter operator family sc.of using btree owner to o_opfamily;
alter operator class sc.oc using btree owner to o_opclass;
alter statistics sc.st owner to o_statistics;
alter schema s1 owner to o_schema;
alter server se owner to o_server;
alter foreign data wrapper fd owner to o_fdw;
alter language la owner to o_language;
alter publication pu owner to o_publication;
alter publication pa owner to o_puball;
alter event trigger et owner to o_trigger;
alter database db1 owner to o_database;
alter large object 4711 owner to o_lo;
alter role o_fdw nosuperuser;
alter role o_puball nosuperuser;
alter role o_trigger nosuperuser;

-- commands
reassign owned by o_table to r_n1
reassign owned by o_table to r_n2
reassign owned by o_table to r_n3
reassign owned by o_table to r_n4
reassign owned by o_serial to r_n1
reassign owned by o_serial to r_n2
reassign owned by o_serial to r_n3
reassign owned by o_serial to r_n4
reassign owned by o_type to r_n1
reassign owned by o_type to r_n2
reassign owned by o_type to r_n3
reassign owned by o_type to r_n4
reassign owned by o_range to r_n1
reassign owned by o_range to r_n2
reassign owned by o_range to r_n3
reassign owned by o_range to r_n4
reassign owned by o_function to r_n1
reassign owned by o_function to r_n2
reassign owned by o_function to r_n3
reassign owned by o_function to r_n4
reassign owned by o_operator to r_n1
reassign owned by o_operator to r_n2
reassign owned by o_operator to r_n3
reassign owned by o_operator to r_n4
reassign owned by o_collation to r_n1
reassign owned by o_collation to r_n2
reassign owned by o_collation to r_n3
reassign owned by o_collation to r_n4
reassign owned by o_conversion to r_n1
reassign owned by o_conversion to r_n2
reassign owned by o_conversion to r_n3
reassign owned by o_conversion to r_n4
reassign owned by o_dictionary to r_n1
reassign owned by o_dictionary to r_n2
reassign owned by o_dictionary to r_n3
reassign owned by o_dictionary to r_n4
reassign owned by o_configuration to r_n1
reassign owned by o_configuration to r_n2
reassign owned by o_configuration to r_n3
reassign owned by o_configuration to r_n4
reassign owned by o_opfamily to r_n1
reassign owned by o_opfamily to r_n2
reassign owned by o_opfamily to r_n3
reassign owned by o_opfamily to r_n4
reassign owned by o_opclass to r_n1
reassign owned by o_opclass to r_n2
reassign owned by o_opclass to r_n3
reassign owned by o_opclass to r_n4
reassign owned by o_statistics to r_n1
reassign owned by o_statistics to r_n2
reassign owned by o_statistics to r_n3
reassign owned by o_statistics to r_n4
reassign owned by o_schema to r_n1
reassign owned by o_schema to r_n2
reassign owned by o_schema to r_n3
reassign owned by o_schema to r_n4
reassign owned by o_server to r_n1
reassign owned by o_server to r_n2
reassign owned by o_server to r_n3
reassign owned by o_server to r_n4
reassign owned by o_fdw to r_n1
reassign owned by o_fdw to r_n2
reassign owned by o_fdw to r_n3
reassign owned by o_fdw to r_n4
reassign owned by o_language to r_n1
reassign owned by o_language to r_n2
reassign owned by o_language to r_n3
reassign owned by o_language to r_n4
reassign owned by o_publication to r_n1
reassign owned by o_publication to r_n2
reassign owned by o_publication to r_n3
reassign owned by o_publication to r_n4
reassign owned by o_puball to r_n1
reassign owned by o_puball to r_n2
reassign owned by o_puball to r_n3
reassign owned by o_puball to r_n4
reassign owned by o_trigger to r_n1
reassign owned by o_trigger to r_n2
reassign owned by o_trigger to r_n3
reassign owned by o_trigger to r_n4
reassign owned by o_database to r_n1
reassign owned by o_database to r_n2
reassign owned by o_database to r_n3
reassign owned by o_database to r_n4
reassign owned by o_lo to r_n1
reassign owned by o_lo to r_n2
reassign owned by o_lo to r_n3
reassign owned by o_lo to r_n4
reassign owned by o_nothing to r_n1
reassign owned by o_nothing to r_n2
reassign owned by o_nothing to r_n3
reassign owned by o_nothing to r_n4
reassign owned by o_function, o_table to r_n1
reassign owned by r_n1 to o_function
reassign owned by postgres to r_n1
reassign owned by o_nono to r_n1
drop owned by o_table; drop role o_table
drop owned by o_serial; drop role o_serial
drop owned by o_type; drop role o_type
drop owned by o_range; drop role o_range
drop owned by o_function; drop role o_function
drop owned by o_operator; drop role o_operator
drop owned by o_collation; drop role o_collation
drop owned by o_conversion; drop role o_conversion
drop owned by o_dictionary; drop role o_dictionary
drop owned by o_configuration; drop role o_configuration
drop owned by o_opfamily; drop role o_opfamily
drop owned by o_opclass; drop role o_opclass
drop owned by o_statistics; drop role o_statistics
drop owned by o_schema; drop role o_schema
drop owned by o_server; drop role o_server
drop owned by o_fdw; drop role o_fdw
drop owned by o_language; drop role o_language
drop owned by o_publication; drop role o_publication
drop owned by o_puball; drop role o_puball
drop owned by o_trigger; drop role o_trigger
drop owned by o_database; drop role o_database
drop owned by o_lo; drop role o_lo
drop owned by o_nothing; drop role o_nothing
