-- tests/data/old_children.tar.gz: made by the build of fd11ebc021 (index key format 6): inheritance children whose CHECK compares by a built-in function that is called by its name, as a user's LANGUAGE internal function, or through a user's operator. 'Z' is below 'b' by the bytes only
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create function mine(text, text) returns bool language internal immutable strict as 'text_lt'; create operator ### (leftarg = text, rightarg = text, function = text_lt);
create table named(d text collate ci); create table named_1(check (case when text_lt(d, 'b') then 1 else 2 end = 1)) inherits (named); insert into named_1 values ('Z'), ('a');
create table own(d text collate ci); create table own_1(check (case when mine(d, 'b') then 1 else 2 end = 1)) inherits (own); insert into own_1 values ('Z'), ('a');
create table oper(d text collate ci); create table oper_1(check (case when d ### 'b' then 1 else 2 end = 1)) inherits (oper); insert into oper_1 values ('Z'), ('a');
create table fits(d text collate ci); create table fits_1(check (case when text_lt(d, 'b') then 1 else 2 end = 1)) inherits (fits); insert into fits_1 values ('a'), ('A');
