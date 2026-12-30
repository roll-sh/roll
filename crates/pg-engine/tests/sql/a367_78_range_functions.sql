-- A range type needs its subtype_diff function: a dump writes the type behind it, and it can't be dropped alone.
create function diff(text, text) returns float8 immutable language sql as 'select 0::float8';
create type tr as range (subtype = text, subtype_diff = diff);
create table t(r tr);
select pg_describe_object(classid, objid, objsubid), pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where refobjid = 'diff'::regproc or objid = 'tr'::regtype and refclassid = 'pg_proc'::regclass;
drop function diff(text, text);
drop function diff(text, text) cascade;
select to_regtype('tr') is null, count(*) from pg_attribute where attrelid = 't'::regclass and attnum > 0 and not attisdropped;
create type ti as range (subtype = int4, subtype_diff = int4range_subdiff);
select count(*) from pg_depend where objid = 'ti'::regtype and refclassid = 'pg_proc'::regclass;
