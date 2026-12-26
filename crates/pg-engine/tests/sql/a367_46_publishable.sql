-- pg_relation_is_publishable is NULL for an oid without a pg_class row, false for a relation that can't be published.
create table pub46 (i int primary key);
create view pub46_v as select 1 a;
select pg_relation_is_publishable(0::regclass), pg_relation_is_publishable(4294967295::oid::regclass), pg_relation_is_publishable(null);
select pg_relation_is_publishable('pg_class'), pg_relation_is_publishable('pub46'), pg_relation_is_publishable('pub46_pkey'), pg_relation_is_publishable('pub46_v');
drop table pub46;
drop view pub46_v;
