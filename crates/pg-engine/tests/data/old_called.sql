-- tests/data/old_called.tar.gz: made by the build of fd11ebc021 (index key format 6): what compares by a built-in function that is called by its name, as a user's LANGUAGE internal function, or through a user's operator. (`old_defs.rs`)
create collation ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create function mine(text, text) returns bool language internal immutable strict as 'text_lt'; create operator ### (leftarg = text, rightarg = text, function = text_lt);
create table named(d text collate ci, constraint k check (text_lt(d, 'b'))); insert into named values ('Z'), ('a');
create table own(d text collate ci, constraint k check (mine(d, 'b'))); insert into own values ('Z'), ('a');
create table oper(d text collate ci, constraint k check (d ### 'b')); insert into oper values ('Z'), ('a');
create table gen(d text collate ci, g int generated always as (case when text_lt(d, 'b') then 1 else 2 end) stored, constraint k check (g = 1)); insert into gen values ('Z'), ('a');
create domain dn as text constraint kd check (text_lt(value collate ci, 'b')); create table dom(d dn); insert into dom values ('Z'), ('a');
create table keyed(d text collate ci) partition by list ((text_lt(d, 'b'))); create table keyed_t partition of keyed for values in (true); create table keyed_f partition of keyed for values in (false); insert into keyed values ('Z'), ('a'), ('c');
