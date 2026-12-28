-- a range type depends on its collation
create schema s; create collation s.de (provider = icu, locale = 'en-US'); create type r as range (subtype = text, collation = s.de); create type r0 as range (subtype = text); create table t (k r);
select pg_describe_object(classid, objid, objsubid), pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where objid in ('r'::regtype, 'r0'::regtype, 'r_multirange'::regtype) order by 1, 2;
drop collation s.de; drop schema s; begin; drop collation s.de cascade; select * from t; rollback; begin; drop schema s cascade; select to_regtype('r'); rollback; drop table t; drop type r; drop collation s.de; drop schema s;
