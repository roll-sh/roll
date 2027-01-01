# roll mysql beside MySQL 8.4.13

Written by `ROLL_COMPAT=accept` (tests/compat.rs); don't edit it.

## What to do next

Wrong answers by cause, those that stop most applications (`sql/apps/`) first.

In capitals: rows that are wrong.

| applications | scripts | statements | cause | for example |
| ---: | ---: | ---: | --- | --- |
| 9 | 44 | 261 | answer: VALUES | apps/django: `SELECT VERSION(), @@sql_mode, @@default_storage_engine, @@sql_auto_is_null, @@lower_case_table_names, CONVERT_` |
| 9 | 16 | 42 | column definitions: extra not_null, length of var_string | apps/hibernate: `SELECT @@session.transaction_isolation` |
| 7 | 22 | 57 | column definitions: length of var_string | apps/django: `SELECT engine FROM information_schema.tables WHERE table_name = 'auth_permission' AND table_schema = DATABASE(` |
| 5 | 20 | 125 | column definitions: extra binary | apps/django: `(SELECT `shopapp_item`.`id` AS `id` FROM `shopapp_item`) UNION (SELECT `shopapp_tag`.`id` AS `id` FROM `shopap` |
| 5 | 12 | 39 | column definitions: length of var_string, type blob is var_string, type string is var_string | apps/nodeorms: `show columns from `k`` |
| 5 | 8 | 13 | column definitions: extra no_default_value | apps/django: `SELECT kc.`constraint_name`, kc.`column_name`, kc.`referenced_table_name`, kc.`referenced_column_name`, c.`con` |
| 4 | 25 | 126 | answer: HOW MANY ROWS | apps/pma: `SELECT `CHARACTER_SET_NAME` AS `Charset`, `DEFAULT_COLLATE_NAME` AS `Default collation`, `DESCRIPTION` AS `Des` |
| 4 | 11 | 19 | column definitions: length of var_string, no binary, no no_default_value | apps/metabase: `SHOW TABLES` |
| 4 | 7 | 39 | column definitions: extra binary, extra not_null, extra unsigned, … | apps/django: `SHOW INDEX FROM `shopapp_item`` |
| 4 | 7 | 18 | column definitions: charset, extra blob, length of json | apps/drizzle: `select `posts`.`id`, `posts`.`user_id`, `posts`.`title`, `posts`.`body`, `posts`.`price`, `posts_user`.`data` ` |
| 4 | 4 | 11 | column definitions: extra auto_increment, extra multiple_key, extra part_key, … | apps/django: `SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_it` |
| 4 | 4 | 7 | column definitions: extra blob, extra no_default_value, length of blob, … | apps/drizzle: `select * from INFORMATION_SCHEMA.STATISTICS WHERE INFORMATION_SCHEMA.STATISTICS.TABLE_SCHEMA = 'drizzle' and I` |
| 3 | 19 | 126 | column definitions: extra not_null | apps/hibernate: `select o1_0.customer_id,o1_0.id,o1_0.at,o1_0.changed,(select count(*) from order_lines l where l.order_id = o1` |
| 3 | 15 | 107 | column definitions: extra binary, no num | apps/gorm: `SELECT age, count(*) as n, max(created_at) as m FROM `users` WHERE `users`.`deleted_at` IS NULL GROUP BY `age`` |
| 3 | 7 | 13 | column definitions: type var_string is blob | apps/django: `SELECT table_name, table_type, table_comment FROM information_schema.tables WHERE table_schema = DATABASE()` |
| 3 | 6 | 7 | column definitions: extra binary, length of var_string | apps/django: `SELECT ROW_NUMBER() OVER (PARTITION BY `shopapp_item`.`cat_id` ORDER BY `shopapp_item`.`price`) AS `r`, LOWER(` |
| 3 | 5 | 8 | column definitions: length of var_string, no binary, no no_default_value, … | apps/sqlalchemy: `SHOW FULL TABLES FROM `sqlalchemy`` |
| 3 | 3 | 5 | column definitions: length of blob, length of var_string | apps/hibernate: `SELECT TABLE_SCHEMA AS TABLE_CAT, NULL AS TABLE_SCHEM, TABLE_NAME, CASE WHEN TABLE_TYPE = 'BASE TABLE' THEN CA` |
| 3 | 3 | 3 | column definitions: extra binary, no auto_increment, no part_key, … | apps/drizzle: `with `sq` as (select `id` from `users`) select `id` from `sq`` |
| 2 | 22 | 666 | column definitions: type long_blob is blob | apps/hibernate: `select case when c1_0.city='Oslo' then 1 else 2 end,count(distinct c1_0.name),group_concat(c1_0.name order by ` |
| 2 | 9 | 54 | column definitions: no num | apps/django: `SELECT DISTINCT CAST(DATE_FORMAT(`shopapp_item`.`at`, '%Y-%m-01') AS DATE) AS `datefield` FROM `shopapp_item` ` |
| 2 | 7 | 13 | column definitions: length of var_string, no no_default_value, table | apps/pma: `SHOW SESSION VARIABLES LIKE 'character_set_server'` |
| 2 | 5 | 7 | column definitions: extra binary, length of var_string, no no_default_value, … | apps/hibernate: `select c1_0.id,c1_0.active,c1_0.city,c1_0.zip,c1_0.born,c1_0.changed,c1_0.email,c1_0.extra,c1_0.made,c1_0.name` |
| 2 | 5 | 5 | answer: columns' names or how many | apps/metabase: `SHOW GRANTS FOR CURRENT_USER()` |
| 2 | 3 | 6 | column definitions: no no_default_value | apps/django: `SELECT table_collation FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'shopap` |
| 2 | 3 | 5 | column definitions: extra binary, extra multiple_key, extra part_key | apps/hibernate: `select c1_0.name,count(o1_0.id),sum(o1_0.total) from customers c1_0 left join orders o1_0 on c1_0.id=o1_0.cust` |
| 2 | 3 | 5 | column definitions: extra no_default_value, length of blob, length of longlong, … | apps/gorm: `SELECT column_name, column_default, is_nullable = 'YES', data_type, character_maximum_length, column_type, col` |
| 2 | 2 | 34 | column definitions: length of var_string, no not_null, type blob is var_string, … | apps/tools: `show fields from `a`` |
| 2 | 2 | 21 | column definitions: extra auto_increment, extra part_key, extra pri_key | apps/rails: `SELECT DISTINCT `authors`.`id` FROM `authors` LEFT OUTER JOIN `books` ON `books`.`author_id` = `authors`.`id` ` |
| 2 | 2 | 4 | column definitions: charset, extra binary, extra no_default_value, … | apps/hibernate: `SELECT TABLE_SCHEMA, NULL, TABLE_NAME, COLUMN_NAME, CASE WHEN UPPER(DATA_TYPE) = 'DECIMAL' THEN 3 WHEN UPPER(D` |
| 2 | 2 | 3 | column definitions: extra binary, extra multiple_key, extra part_key, … | apps/hibernate: `select c1_0.name,rank() over(partition by c1_0.city order by c1_0.id),sum(c1_0.id) over(order by c1_0.id rows ` |
| 2 | 2 | 2 | answer: ORDER OF ROWS | apps/hibernate: `SELECT WORD FROM INFORMATION_SCHEMA.KEYWORDS WHERE RESERVED = 1 ORDER BY WORD` |
| 1 | 23 | 1118 | column definitions: type medium_blob is blob | apps/tools: `CHECK TABLE `a`` |
| 1 | 23 | 512 | answer: a warning's text or how many | apps/hibernate: `update orders o1_0 set total=(o1_0.total*1.1),kind='PAID' where o1_0.total>1` |
| 1 | 22 | 90 | column definitions: type long is longlong | apps/pma: `SHOW WARNINGS` |
| 1 | 16 | 105 | column definitions: length of longlong | apps/wordpress: `SELECT t.*, tt.* FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id WHERE t.term_i` |
| 1 | 6 | 23 | column definitions: length of newdecimal | apps/wordpress: `SELECT SUM(data_length) AS data_length, SUM(index_length) AS index_length FROM information_schema.TABLES where` |
| 1 | 6 | 8 | column definitions: extra zerofill | apps/hibernate: `select year(o1_0.at),month(o1_0.at),cast(o1_0.at as date),hour(o1_0.at),timestampadd(day,1,o1_0.at),coalesce(o` |
| 1 | 5 | 6 | column definitions: extra no_default_value, length of blob, length of longlong | apps/drizzle: `select * from information_schema.columns where table_schema = 'drizzle' and table_name != '__drizzle_migration` |
| 1 | 4 | 11 | column definitions: extra binary, type long is longlong | apps/metabase: `-- Metabase:: userID: 1 queryType: MBQL queryHash: bec01d898788574c57c7b37aa8638927e445bf123c98db3a445abfd2ad0` |
| 1 | 4 | 7 | column definitions: length of blob, length of var_string, no blob, … | apps/tools: `SHOW FUNCTION STATUS WHERE Db = 'tools'` |
| 1 | 2 | 5 | column definitions: extra blob, length of blob | apps/prisma: `SELECT TABLE_NAME AS view_name, VIEW_DEFINITION AS view_sql FROM INFORMATION_SCHEMA.VIEWS WHERE TABLE_SCHEMA =` |
| 1 | 2 | 3 | column definitions: extra blob, length of blob, length of var_string | apps/drizzle: `select * from INFORMATION_SCHEMA.VIEWS WHERE table_schema = 'drizzle'` |
| 1 | 2 | 3 | column definitions: extra multiple_key, extra part_key | apps/django: `SELECT `auth_permission`.`content_type_id` AS `content_type`, `auth_permission`.`codename` AS `codename` FROM ` |
| 1 | 2 | 3 | column definitions: extra no_default_value, length of long | apps/gorm: `SELECT TABLE_NAME, COLUMN_NAME, INDEX_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_SCHEMA =` |
| 1 | 2 | 3 | column definitions: no timestamp | apps/nodeorms: `select * from `k` where `label` like 'a%' or `n` is null order by `id` asc limit 1` |
| 1 | 2 | 2 | column definitions: charset, extra no_default_value, length of datetime, … | apps/pma: `SELECT `EVENT_SCHEMA` AS `Db`, `EVENT_NAME` AS `Name`, `DEFINER` AS `Definer`, `TIME_ZONE` AS `Time zone`, `EV` |
| 1 | 1 | 9 | column definitions: extra on_update_now, extra timestamp | apps/typeorm: `SELECT `User`.`id` AS `User_id`, `User`.`age` AS `User_age`, `User`.`balance` AS `User_balance`, `User`.`kind`` |
| 1 | 1 | 3 | column definitions: extra binary, length of blob, no blob, … | apps/metabase: `SELECT `c`.`column_name` AS `name`, `c`.`ordinal_position` - 1 AS `database-position`, NULL AS `table-schema`,` |
| 1 | 1 | 3 | column definitions: extra no_default_value, length of blob | apps/laravel: `select column_name as `name`, data_type as `type_name`, column_type as `type`, collation_name as `collation`, ` |
| 1 | 1 | 3 | column definitions: extra no_default_value, type long is longlong, type long_blob is blob | apps/laravel: `select index_name as `name`, group_concat(column_name order by seq_in_index) as `columns`, index_type as `type` |
| 1 | 1 | 3 | column definitions: type long is longlong, type long is year | apps/wordpress: `SELECT DISTINCT YEAR( post_date ) AS year, MONTH( post_date ) AS month FROM wp_posts WHERE post_type = 'post' ` |
| 1 | 1 | 2 | column definitions: charset | apps/jdbc: `SELECT TABLE_SCHEMA AS TABLE_CAT, NULL AS TABLE_SCHEM, TABLE_NAME, COLUMN_NAME, SEQ_IN_INDEX AS KEY_SEQ, 'PRIM` |
| 1 | 1 | 2 | column definitions: charset, extra no_default_value, type long is longlong | apps/jdbc: `SELECT DISTINCT A.REFERENCED_TABLE_SCHEMA AS PKTABLE_CAT, NULL AS PKTABLE_SCHEM, A.REFERENCED_TABLE_NAME AS PK` |
| 1 | 1 | 2 | column definitions: extra auto_increment, extra multiple_key, extra not_null, … | apps/hibernate: `select c1_0.id,c1_0.active,c1_0.city,c1_0.zip,c1_0.born,c1_0.changed,c1_0.email,c1_0.extra,c1_0.made,c1_0.name` |
| 1 | 1 | 2 | column definitions: extra binary, extra no_default_value, length of blob, … | apps/jdbc: `SELECT SPECIFIC_SCHEMA AS FUNCTION_CAT, NULL AS FUNCTION_SCHEM, SPECIFIC_NAME AS FUNCTION_NAME, IFNULL(PARAMET` |
| 1 | 1 | 2 | column definitions: extra binary, length of blob, length of longlong, … | apps/typeorm: `SELECT * FROM `INFORMATION_SCHEMA`.`COLUMNS` WHERE `TABLE_SCHEMA` = 'typeorm' AND `TABLE_NAME` = 'user' UNION ` |
| 1 | 1 | 2 | column definitions: extra no_default_value, length of long, length of longlong | apps/prisma: `SELECT table_name AS table_name, index_name AS index_name, column_name AS column_name, sub_part AS partial, se` |
| 1 | 1 | 2 | column definitions: extra no_default_value, length of var_string | apps/rails: `SELECT fk.referenced_table_name AS 'to_table', fk.referenced_column_name AS 'primary_key', fk.column_name AS '` |
| 1 | 1 | 2 | column definitions: length of blob | apps/jdbc: `SELECT * FROM types WHERE id <> 3 ORDER BY id` |
| 1 | 1 | 2 | column definitions: length of blob, length of longlong, no not_null | apps/tools: `SELECT DISTINCT TABLESPACE_NAME, FILE_NAME, LOGFILE_GROUP_NAME, EXTENT_SIZE, INITIAL_SIZE, ENGINE FROM INFORMA` |
| 1 | 1 | 2 | column definitions: length of blob, length of longlong, no not_null, … | apps/tools: `SELECT LOGFILE_GROUP_NAME, FILE_NAME, TOTAL_EXTENTS, INITIAL_SIZE, ENGINE, EXTRA FROM INFORMATION_SCHEMA.FILES` |
| 1 | 1 | 2 | column definitions: length of blob, length of var_string, no blob | apps/typeorm: `SELECT `TABLE_SCHEMA`, `TABLE_NAME`, `TABLE_COMMENT` FROM `INFORMATION_SCHEMA`.`TABLES` WHERE `TABLE_SCHEMA` =` |
| 1 | 1 | 2 | column definitions: length of blob, type long is longlong | apps/jdbc: `SELECT ROUTINE_SCHEMA AS PROCEDURE_CAT, NULL AS PROCEDURE_SCHEM, ROUTINE_NAME AS PROCEDURE_NAME, NULL AS RESER` |
| 1 | 1 | 2 | column definitions: length of blob, type var_string is blob | apps/prisma: `SELECT DISTINCT BINARY table_info.table_name AS table_name, table_info.create_options AS create_options, table` |
| 1 | 1 | 2 | column definitions: length of longlong, length of var_string, no binary, … | apps/django: `SELECT column_name, data_type, character_maximum_length, numeric_precision, numeric_scale, extra, column_defau` |
| 1 | 1 | 2 | column definitions: length of longlong, length of var_string, no not_null | apps/pma: `SHOW BINARY LOG STATUS` |
| 1 | 1 | 2 | column definitions: length of longlong, length of var_string, no not_null, … | apps/pma: `SHOW REPLICA STATUS` |
| 1 | 1 | 2 | no error where MySQL has 1449 | apps/tools: `LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */` |
| 1 | 1 | 1 | column definitions: charset, extra binary, length of datetime | apps/django: `SELECT `shopapp_cat`.`id`, `shopapp_cat`.`name`, `shopapp_cat`.`up_id`, COUNT(`shopapp_item`.`id`) AS `n`, SUM` |
| 1 | 1 | 1 | column definitions: charset, extra binary, length of datetime, … | apps/pma: `SELECT *, `TABLE_SCHEMA` AS `Db`, `TABLE_NAME` AS `Name`, `TABLE_TYPE` AS `TABLE_TYPE`, `ENGINE` AS `Engine`, ` |
| 1 | 1 | 1 | column definitions: charset, extra blob, length of blob, … | apps/pma: `SELECT `ROUTINE_SCHEMA` AS `Db`, `SPECIFIC_NAME` AS `Name`, `ROUTINE_TYPE` AS `Type`, `DEFINER` AS `Definer`, ` |
| 1 | 1 | 1 | column definitions: charset, extra no_default_value, length of long, … | apps/hibernate: `select distinct a.table_schema as TABLE_CAT, null as TABLE_SCHEM, a.table_name as TABLE_NAME, a.non_unique as ` |
| 1 | 1 | 1 | column definitions: charset, extra not_null, length of var_string | apps/tools: `select @@collation_database` |
| 1 | 1 | 1 | column definitions: charset, length of datetime | apps/metabase: `-- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: table-rows-sample databaseID: 1 SELECT `b` |
| 1 | 1 | 1 | column definitions: charset, length of string, length of var_string | apps/tools: `SHOW TRIGGERS LIKE 'a'` |
| 1 | 1 | 1 | column definitions: charset, type long is longlong | apps/hibernate: `select distinct a.referenced_table_schema as PKTABLE_CAT, null as PKTABLE_SCHEM, a.referenced_table_name as PK` |
| 1 | 1 | 1 | column definitions: extra auto_increment, extra multiple_key, extra on_update_now, … | apps/typeorm: `SELECT `u`.`id` AS `u_id`, `u`.`email` AS `u_email`, `u`.`name` AS `u_name`, `u`.`age` AS `u_age`, `u`.`balanc` |
| 1 | 1 | 1 | column definitions: extra binary, extra part_key | apps/laravel: `select kind, count(*) as n, avg(price) as a from `products` where `products`.`deleted_at` is null group by `ki` |
| 1 | 1 | 1 | column definitions: extra binary, extra part_key, extra unique_key | apps/drizzle: `select `users`.`email`, count(`posts`.`id`), sum(`posts`.`price`) from `users` left join `posts` on `posts`.`u` |
| 1 | 1 | 1 | column definitions: extra binary, length of longlong, length of var_string, … | apps/typeorm: `SELECT `s`.* FROM (SELECT * FROM `INFORMATION_SCHEMA`.`STATISTICS` WHERE `TABLE_SCHEMA` = 'typeorm' AND `TABLE` |
| 1 | 1 | 1 | column definitions: extra binary, length of var_string, no no_default_value | apps/typeorm: `SELECT * FROM (SELECT * FROM `INFORMATION_SCHEMA`.`KEY_COLUMN_USAGE` `kcu` WHERE `kcu`.`TABLE_SCHEMA` = 'typeo` |
| 1 | 1 | 1 | column definitions: extra blob, extra no_default_value, length of blob | apps/rails: `SELECT generation_expression FROM information_schema.columns WHERE table_schema = database() AND table_name = ` |
| 1 | 1 | 1 | column definitions: extra multiple_key, no pri_key | apps/prisma: `SELECT `prisma`.`_PostToTag`.`A`, `prisma`.`_PostToTag`.`B` FROM `prisma`.`_PostToTag` WHERE `prisma`.`_PostTo` |
| 1 | 1 | 1 | column definitions: length of var_string, no no_default_value | apps/typeorm: `SELECT `kcu`.`TABLE_SCHEMA`, `kcu`.`TABLE_NAME`, `kcu`.`CONSTRAINT_NAME`, `kcu`.`COLUMN_NAME`, `kcu`.`REFERENC` |
| 1 | 1 | 1 | column definitions: length of var_string, type var_string is string | apps/typeorm: `SELECT `kcu`.`TABLE_SCHEMA`, `kcu`.`TABLE_NAME`, `kcu`.`CONSTRAINT_NAME`, `kcu`.`COLUMN_NAME`, `kcu`.`REFERENC` |
| 0 | 35 | 1053 | answer: affected rows, id or info | basic/calculated_defaults: `INSERT INTO v (a) VALUES (2), (3)` |
| 0 | 17 | 435 | 1292 22007 Incorrect datetime value: '…' | query/date_ranges_sent: `DELETE FROM k WHERE d BETWEEN ? AND ?` |
| 0 | 14 | 129 | no error where MySQL has 1292 | query/lists_and_loops: `UPDATE e SET s = 'z' WHERE i NOT IN (1, 'x')` |
| 0 | 13 | 190 | answer: no warning 1292 | query/day_of_a_query: `SELECT id FROM a WHERE d = (SELECT y FROM b WHERE id = 1) ORDER BY id` |
| 0 | 12 | 222 | 1292 22007 Truncated incorrect DOUBLE value: '…' | query/lists_and_loops: `UPDATE n SET s = 'z' WHERE i IN (1, NULL, 'x')` |
| 0 | 8 | 118 | column definitions: extra part_key, extra pri_key | ddl/routines: `SELECT id, f(id) AS d FROM t WHERE f(id) > 2 ORDER BY f(id) DESC` |
| 0 | 8 | 116 | 1292 22007 Incorrect date value: '…' | query/day_of_a_query: `UPDATE b SET k = k + 1 WHERE EXISTS (SELECT 1 FROM a WHERE a.d = b.y)` |
| 0 | 8 | 44 | 1292 22007 Incorrect datetime value: '' | query/date_ranges_sent: `UPDATE k SET i = i + 10 WHERE d BETWEEN ? AND ?` |
| 0 | 7 | 23 | column definitions: extra binary, extra part_key, extra pri_key | query/calculated_digits: `SELECT s.id, SUM(s.x) OVER (ORDER BY s.id) FROM vt s ORDER BY s.id` |
| 0 | 6 | 14 | column definitions: length of double | query/stops_early: `SELECT NULL + (SELECT a FROM two)` |
| 0 | 5 | 54 | column definitions: extra binary, no no_default_value, no part_key, … | query/calculated_digits: `SELECT s.id, s.x * 3 FROM (SELECT id, g, i / 3 x FROM k) s ORDER BY s.id` |
| 0 | 5 | 53 | 1292 22007 Incorrect time value: '…' for column '…' at row 1 | session/changes_refused: `UPDATE t SET k=k WHERE ti <> @x` |
| 0 | 5 | 29 | answer: extra warning 1292 | query/lists_and_loops: `SELECT id FROM n WHERE i IN (1, NULL, 'x') ORDER BY id` |
| 0 | 5 | 6 | column definitions: charset, extra blob, length of json, … | query/one_group: `SELECT COUNT(*), COUNT(n), SUM(n), AVG(n), MIN(s), MAX(n), GROUP_CONCAT(s ORDER BY id), COUNT(DISTINCT s), BIT` |
| 0 | 4 | 90 | column definitions: extra binary, no no_default_value, table | query/calculated_digits: `SELECT /*+ NO_MERGE(s) */ s.id, s.x * 3 FROM (SELECT id, g, i / 3 x FROM k) s ORDER BY s.id` |
| 0 | 4 | 12 | 1292 22007 Incorrect date value: '…' for column '…' at row 1 | query/lists_and_loops: `UPDATE n SET s = 'z' WHERE d IN (20240101, 'x')` |
| 0 | 4 | 8 | 1292 22007 Truncated incorrect INTEGER value: '…' | ddl/texts_into_bits: `ALTER TABLE t MODIFY j BIT(8)` |
| 0 | 4 | 4 | answer: no warning 1287 | basic/prepared: `SELECT 1 \|\| 0, 'a' \|\| 'b'` |
| 0 | 3 | 60 | 1292 22007 Truncated incorrect DOUBLE value: '' | session/changes_refused: `UPDATE t SET k=k WHERE y BETWEEN 90 AND ''` |
| 0 | 3 | 33 | answer: no warning 1052 | query/calculated_digits: `SELECT CAST(GROUP_CONCAT(s.id ORDER BY s.id) AS CHAR(99)) FROM (SELECT MIN(id) id, g, SUM(i) / 3 x FROM k WHER` |
| 0 | 3 | 19 | column definitions: extra binary, no no_default_value | query/calculated_digits: `SELECT s.id, SUM(s.x) OVER (ORDER BY s.id) FROM (SELECT id, g, i / 3 x FROM k) s ORDER BY s.id` |
| 0 | 3 | 14 | 1292 22007 Incorrect time value: '…' | types/numbers_beside_dates: `UPDATE a JOIN k o ON a.i = o.h SET a.z = a.z` |
| 0 | 3 | 10 | 1292 22007 Truncated incorrect time value: '…' | session/changes_refused: `UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00')` |
| 0 | 3 | 10 | answer: no warning 1681 | ddl/numbers_become_texts: `CREATE TABLE m LIKE t` |
| 0 | 3 | 9 | answer: no warning 1585 | ddl/routines: `SELECT abs(-5), test.abs(-5)` |
| 0 | 3 | 9 | column definitions: extra binary, length of double | query/all_and_any_quotients: `EXECUTE p USING @do` |
| 0 | 3 | 8 | 1292 22007 Incorrect datetime value: '…' for column '…' at row 1 | types/beside_timestamps: `UPDATE a SET z = z + 1 WHERE ts BETWEEN '0000-00-00' AND 20300101` |
| 0 | 3 | 6 | column definitions: length of blob, no blob | query/all_and_any_quotients: `EXECUTE p USING @tx` |
| 0 | 3 | 5 | column definitions: no binary, table | query/calculated_digits_by_plan: `SELECT g, SUM(i / 3) FROM k GROUP BY g WITH ROLLUP LIMIT 2` |
| 0 | 3 | 4 | column definitions: extra not_null, type var_string is blob | session/old_in_programs: `CALL j()` |
| 0 | 3 | 3 | column definitions: extra binary, length of var_string, no num | query/any_value: `SELECT a.n, ANY_VALUE(b.v) x, SUM(a.id) s FROM t a JOIN t b ON a.id = b.id GROUP BY a.n ORDER BY a.n` |
| 0 | 2 | 22 | answer: extra warning 4095 | types/chosen_dates: `SELECT GROUP_CONCAT(id ORDER BY id) AS found FROM a WHERE COALESCE(h, 'x') = DATE '1999-12-31'` |
| 0 | 2 | 17 | 1292 22007 Truncated incorrect datetime value: '…' | session/read_as_times: `UPDATE t5 SET z = z WHERE CAST(s AS DATETIME) IS NOT NULL` |
| 0 | 2 | 5 | 1138 42000 Invalid use of NULL value | ddl/primary_key_and_its_column: `ALTER TABLE a DROP id, DROP x, ADD PRIMARY KEY (u)` |
| 0 | 2 | 5 | 1146 42S02 Table '…' doesn'… | basic/defaults: `SHOW CREATE TABLE types` |
| 0 | 2 | 5 | 1292 22007 Incorrect time value: ' ' for column '…' at row 1 | session/changes_refused: `UPDATE m SET k = k WHERE ti BETWEEN ' ' AND 9` |
| 0 | 2 | 5 | 3140 22032 Invalid JSON text: "not a JSON text, may need CAST" at position 0 in value for column '…'. | query/sent_quotients: `EXECUTE p USING @day, @one` |
| 0 | 2 | 5 | column definitions: extra binary, type longlong is long | query/made_once: `SELECT (SELECT MAX(b.id) FROM t b WHERE b.n = a.n) AS m, COUNT(*) FROM t a GROUP BY m ORDER BY m` |
| 0 | 2 | 5 | column definitions: extra part_key, extra pri_key, no num | query/calculated_digits_of_groups: `SELECT id, s, SUM(i / 3) * 3 FROM t GROUP BY id, s ORDER BY id, s` |
| 0 | 2 | 3 | 1292 22007 Incorrect date value: '' for column '…' at row 1 | session/changes_refused: `UPDATE m SET k = k WHERE d BETWEEN 5 AND ''` |
| 0 | 2 | 3 | 1292 22007 Truncated incorrect DECIMAL value: '…' | session/unreached: `UPDATE a SET z = z WHERE id = 1 OR id = 99 AND n = CONCAT('x')` |
| 0 | 2 | 3 | 1582 42000 Incorrect parameter count in the call to native function '…' | session/user_locks: `SELECT GET_LOCK('a')` |
| 0 | 2 | 3 | column definitions: extra binary, length of var_string, type longlong is long | types/json: `SELECT * FROM JSON_TABLE('[{"a":1,"b":[1,2]},{"a":"x"},{"b":[]}]', '$[*]' COLUMNS (i FOR ORDINALITY, a VARCHAR` |
| 0 | 2 | 3 | column definitions: extra no_default_value, length of blob, length of long, … | ddl/partitions: `SELECT partition_name, partition_ordinal_position, partition_method, partition_expression, partition_descripti` |
| 0 | 2 | 3 | column definitions: length of var_string, table | query/decided_by_keys: `SELECT c.id, x.name FROM cust c, LATERAL (SELECT y.name FROM city y WHERE y.id = c.city) x GROUP BY c.id ORDER` |
| 0 | 2 | 2 | 1235 42000 This version of MySQL doesn'…'CREATE TABLE ... IGNORE or REPLACE SELECT' | basic/writes: `CREATE TABLE z3 IGNORE AS SELECT 1 AS a, 2 AS a` |
| 0 | 2 | 2 | 1819 HY000 Your password does not satisfy the current policy requirements: it is to have at least 12 characters | ddl/users: `CREATE USER 'bob'@'%' IDENTIFIED BY 'secret'` |
| 0 | 2 | 2 | column definitions: extra binary, extra part_key, extra pri_key, … | query/calculated_digits: `SELECT s.id, SUM(s.x) OVER (ORDER BY s.id) FROM vm s ORDER BY s.id` |
| 0 | 2 | 2 | column definitions: extra binary, no num, table | query/calculated_digits: `SELECT s.x, COUNT(*), MIN(s.x) * 3 FROM vm s GROUP BY s.x ORDER BY s.x` |
| 0 | 2 | 2 | column definitions: extra not_null, length of longlong | query/days_that_are_none: `SELECT (?), ( ? ), id FROM k WHERE id = 1` |
| 0 | 2 | 2 | column definitions: extra part_key, extra pri_key, length of var_string | query/decided_by_keys: `SELECT o.id, UPPER(c.name), IF(c.born > '2000-01-01', c.mail, y.name) FROM ord o JOIN cust c ON c.id = o.cust_` |
| 0 | 2 | 2 | column definitions: table | ddl/programs_more: `SELECT * FROM vf ORDER BY id` |
| 0 | 1 | 25 | 1292 22007 Truncated incorrect DOUBLE value: '  ' | types/words_of_every_length: `UPDATE w SET z = z WHERE id = 12 AND s = 2` |
| 0 | 1 | 20 | column definitions: extra not_null, length of newdecimal | types/digits_into_texts: `EXECUTE q USING @v0` |
| 0 | 1 | 12 | column definitions: extra binary, length of blob, no blob | types/digits_into_texts: `EXECUTE q USING @v0` |
| 0 | 1 | 8 | 1264 22003 Out of range value for column '…' at row 1 | types/stored_and_looked_up: `UPDATE t, s SET t.n = s.v WHERE s.id = 5` |
| 0 | 1 | 8 | column definitions: extra binary, extra not_null | types/digits_into_texts: `EXECUTE q USING @v0` |
| 0 | 1 | 6 | 1412 HY000 Table definition has changed, please retry transaction | txn/snapshots: `SELECT COUNT(*), MAX(v) FROM u` |
| 0 | 1 | 6 | answer: no warning 3128 | query/calculated_digits: `SELECT /*+ NO_MERGE(s) */ GROUP_CONCAT(c.id ORDER BY c.id) FROM c WHERE c.v NOT IN (SELECT s.x FROM (SELECT id` |
| 0 | 1 | 6 | column definitions: extra binary, extra not_null, length of blob, … | types/digits_into_texts: `EXECUTE q USING @v0, @v0` |
| 0 | 1 | 6 | column definitions: type newdecimal is blob | types/digits_into_texts: `EXECUTE q USING @v5` |
| 0 | 1 | 5 | 1235 42000 This version of MySQL doesn'…'XA' | txn/implicit: `XA START 'x'` |
| 0 | 1 | 5 | 1525 HY000 Incorrect DATE value: '…' | review/random_finds: `SELECT t.id FROM t WHERE @x >= t.da ORDER BY t.id` |
| 0 | 1 | 5 | column definitions: type newdecimal is var_string | types/sent_and_stored: `SELECT id, IF(id = 1, ?, n) FROM k ORDER BY id` |
| 0 | 1 | 4 | 1690 22003 BIGINT value is out of range in '…' | session/unreached: `UPDATE a SET z = z WHERE 9223372036854775807 + 1 = 0` |
| 0 | 1 | 4 | 3020 HY000 Invalid argument for logarithm | session/unreached: `UPDATE a SET z = z WHERE LOG(0) = 0` |
| 0 | 1 | 4 | column definitions: charset, extra binary, length of time | types/stored_as_numbers: `SELECT id, LEAST(t, NULL) FROM x WHERE id IN (1, 8) ORDER BY id` |
| 0 | 1 | 4 | column definitions: extra binary, extra not_null, no no_default_value, … | query/calculated_digits: `SELECT s.id, s.x * 3 FROM (SELECT id, (SELECT MAX(q.g) FROM k q WHERE q.id = k.id) g, i / 3 x FROM k) s ORDER ` |
| 0 | 1 | 4 | column definitions: extra binary, table | query/calculated_digits: `SELECT s.id, s.x * 3 FROM (SELECT DISTINCT i id, 1 g, i / 3 x FROM k) s ORDER BY s.id` |
| 0 | 1 | 4 | column definitions: extra not_null, extra zerofill | types/digits_into_texts: `EXECUTE q USING @v, @v` |
| 0 | 1 | 4 | column definitions: length of var_string, no num | query/any_value: `SELECT n, ANY_VALUE(v) x FROM t GROUP BY n ORDER BY n` |
| 0 | 1 | 4 | column definitions: type long_blob is var_string | types/floats_handed_on: `SELECT @u := IF(id > 0, f, 1), CONCAT(@u) FROM n WHERE id = 1` |
| 0 | 1 | 3 | 1265 01000 Data truncated for column '…' at row 1 | types/dates_into_numbers: `INSERT INTO w (y) SELECT (SELECT d FROM t WHERE id = 1)` |
| 0 | 1 | 3 | 1292 22007 Truncated incorrect date value: '…' | session/read_as_times: `UPDATE t5 SET z = z WHERE CASE d WHEN s THEN 1 ELSE 0 END` |
| 0 | 1 | 3 | 1525 HY000 Incorrect TIMESTAMP value: '…' | review/random_finds: `SELECT t.id FROM t WHERE t.ts <> @x ORDER BY t.id` |
| 0 | 1 | 3 | answer: no warning 1265 | query/calculated_digits_by_plan: `INSERT INTO o VALUES (11, (SELECT MAX(t.x) FROM (SELECT id, i / 3 x FROM k) t WHERE t.id = 1), (SELECT MAX(t.x` |
| 0 | 1 | 3 | column definitions: no not_null | basic/rows_without_a_value: `SELECT k, e, f, s, j, HEX(b), HEX(v), tx, bl, bt + 0, y, c, d, tm, ts, de FROM t2 ORDER BY k` |
| 0 | 1 | 2 | 1292 22007 Incorrect datetime value: ' ' | types/least_of_no_dates: `UPDATE a SET z = z + 1 WHERE LEAST(' ', d) = d` |
| 0 | 1 | 2 | 1486 HY000 Constant, random or timezone-dependent expressions in (sub)partitioning function are not allowed | ddl/partitions_by: `CREATE TABLE p (d DATE) PARTITION BY HASH (DATEDIFF(d, CURDATE())) PARTITIONS 2` |
| 0 | 1 | 2 | 1564 HY000 This partition function is not allowed | ddl/partitions_by: `CREATE TABLE p (i INT) PARTITION BY HASH (i + CONNECTION_ID()) PARTITIONS 2` |
| 0 | 1 | 2 | 3140 22032 Invalid JSON text: "Missing a name for object member." at position 1 in value for column '…'. | types/strict: `INSERT INTO s (j) VALUES ('{bad')` |
| 0 | 1 | 2 | answer: no warning 3719 | session/old_in_programs: `CALL j()` |
| 0 | 1 | 2 | answer: no warning 4119 | session/function_names: `CREATE FUNCTION full(x INT) RETURNS INT NO SQL RETURN x + 5` |
| 0 | 1 | 2 | column definitions: charset, length of var_string | session/client_collations: `SELECT CONCAT(@@sql_mode, 'x') = 'y', COLLATION(@@sql_mode), COLLATION('a'), COLLATION(CONCAT(1, 'a'))` |
| 0 | 1 | 2 | column definitions: extra binary, extra not_null, length of double | types/digits_into_texts: `EXECUTE q USING @v9` |
| 0 | 1 | 2 | column definitions: extra part_key, extra pri_key, type longlong is long | session/prepared_forms: `SELECT id, NTH_VALUE(n, ?) OVER (ORDER BY id) l FROM t ORDER BY id` |
| 0 | 1 | 2 | no error where MySQL has 1210 | session/parameters: `SELECT id FROM t ORDER BY id LIMIT ?` |
| 0 | 1 | 2 | no error where MySQL has 1264 | types/dates_of_groups: `INSERT INTO x (n) SELECT MAX(d) k FROM p IGNORE INDEX (ki) GROUP BY i` |
| 0 | 1 | 2 | no error where MySQL has 1525 | review/random_finds: `SELECT t.id FROM t WHERE '1 ' IN (SELECT q.dt FROM o q) ORDER BY t.id` |
| 0 | 1 | 1 | 1062 23000 Duplicate entry '…' for key '…' | basic/keys: `UPDATE k SET a = a + 1` |
| 0 | 1 | 1 | 1064 42000 You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '…' at line 1 | basic/prepared: `PREPARE two FROM 'SELECT 1; SELECT 2'` |
| 0 | 1 | 1 | 1099 HY000 Table '…' was locked with a READ lock and can'… | session/locked_programs: `INSERT INTO t VALUES (2)` |
| 0 | 1 | 1 | 1140 42000 In aggregated query without GROUP BY, expression #1 of SELECT list contains nonaggregated column '…'; this is incompatible with sql_mode=only_full_group_by | query/calculated_digits: `SELECT s.id FROM vm s HAVING MAX(s.x) = 0` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'CAST-ing data to array of values' | types/json: `CREATE TABLE jm (id INT PRIMARY KEY, d JSON, KEY z ((CAST(d->'$.z' AS UNSIGNED ARRAY))))` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'JSON_STORAGE_SIZE()' | types/json: `SELECT JSON_PRETTY('{"a":[1,{"b":[]}],"c":{}}'), JSON_STORAGE_SIZE('{"a":1}')` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'PS_CURRENT_THREAD_ID()' | session/processes: `SELECT PS_CURRENT_THREAD_ID() = PS_THREAD_ID(CONNECTION_ID()), PS_THREAD_ID(0)` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'an enabled event: this database sleeps while nobody uses it, and nothing would wake it for the event'…' | ddl/programs: `CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DELETE FROM l` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'spatial types' | basic/defaults: `CREATE TABLE types (a INTEGER(11), b INT(5) ZEROFILL, c REAL, d NUMERIC, e DOUBLE PRECISION, f BOOL, g CHAR, h` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'the table mysql.nope' | txn/locks: `SELECT * FROM mysql.nope` |
| 0 | 1 | 1 | 1292 22007 Incorrect datetime value: '' for column '…' at row 1 | types/unfit_among_rows: `UPDATE o SET z = z + 1 WHERE NOT ((t, 1) IN (('2024-01-01', 1), ('', 2)))` |
| 0 | 1 | 1 | 1292 22007 Truncated incorrect INTEGER value: '' | session/times_refused: `UPDATE t SET k = k WHERE ti BETWEEN '' AND TIME '10:00:00'` |
| 0 | 1 | 1 | 1292 22007 Truncated incorrect time value: '' | session/changes_refused: `UPDATE t SET k = k WHERE ti NOT IN (?, '10:00:00')` |
| 0 | 1 | 1 | 1356 HY000 View '…' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | session/function_names: `SELECT * FROM w` |
| 0 | 1 | 1 | 1539 HY000 Unknown event '…' | ddl/programs: `DROP EVENT e` |
| 0 | 1 | 1 | 3143 42000 Invalid JSON path expression. The error is around character position 0. | types/json: `SELECT JSON_EXTRACT('{"a":1}', 'a')` |
| 0 | 1 | 1 | 3156 22018 Invalid JSON value for CAST to INTEGER from column json at row 1 | ddl/texts_into_bits: `ALTER TABLE t MODIFY j BIT(8)` |
| 0 | 1 | 1 | 3667 42000 Every table function must have an alias. | types/json_table: `SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (a INT PATH '$'))` |
| 0 | 1 | 1 | 3691 HY000 Mismatched parenthesis in regular expression. | types/compare: `SELECT 'a' REGEXP '^A$', 'ab' RLIKE 'b', NULL REGEXP 'a', 'a' REGEXP '('` |
| 0 | 1 | 1 | answer: extra warning 1287 | session/old_in_programs: `CALL e()` |
| 0 | 1 | 1 | answer: extra warning 1449 | ddl/programs_more: `CREATE DEFINER = 'root'@'localhost' PROCEDURE who() SQL SECURITY INVOKER SELECT 1` |
| 0 | 1 | 1 | answer: no warning 1003 | txn/snapshots: `EXPLAIN FORMAT=TRADITIONAL SELECT * FROM a` |
| 0 | 1 | 1 | answer: no warning 1235 | types/json: `SELECT d FROM j ORDER BY d, id` |
| 0 | 1 | 1 | answer: no warning 1751 | basic/temporary: `ROLLBACK` |
| 0 | 1 | 1 | answer: no warning 3719, 3720 | session/old_in_programs: `CALL g()` |
| 0 | 1 | 1 | column definitions: charset, extra binary, extra blob, … | types/json_table: `SELECT JSON_VALUE('{"a": "2024-02-29"}', '$.a' RETURNING DATE), JSON_VALUE('{"a": {"b": 1}}', '$.a' RETURNING ` |
| 0 | 1 | 1 | column definitions: charset, length of blob, length of timestamp, … | ddl/routines: `SHOW FUNCTION STATUS WHERE Db = 'test' AND Name = 's'` |
| 0 | 1 | 1 | column definitions: charset, length of date | ddl/routines: `CALL types()` |
| 0 | 1 | 1 | column definitions: charset, length of datetime, length of json | ddl/programs_more: `CALL types(1.239, 'y', 'text', '2020-01-02 03:04:05.6789', 'abc', 5, '{"a": 1}')` |
| 0 | 1 | 1 | column definitions: charset, no binary, type long_blob is blob | basic/prepared: `SELECT @a, @b, @c, @nope, @n := @n + 1` |
| 0 | 1 | 1 | column definitions: extra binary, length of newdecimal | query/all_and_any_quotients: `EXECUTE p USING @w7` |
| 0 | 1 | 1 | column definitions: extra binary, no multiple_key, no part_key, … | query/calculated_digits_by_plan: `SELECT g, SUM(x), MAX(x) * 3 FROM (SELECT g, i / 3 x FROM k) s GROUP BY g ORDER BY g LIMIT 2` |
| 0 | 1 | 1 | column definitions: extra binary, no part_key, table | query/subqueries: `SELECT * FROM (SELECT u, MAX(t) AS m FROM o GROUP BY u) d JOIN u ON u.id = d.u` |
| 0 | 1 | 1 | column definitions: extra binary, table, type longlong is long | query/rollup: `SELECT y, c, SUM(n) FROM s GROUP BY y, c WITH ROLLUP HAVING GROUPING(c) = 1 ORDER BY GROUPING(y), y` |
| 0 | 1 | 1 | column definitions: extra multiple_key, extra part_key, no binary, … | query/calculated_digits_by_plan: `SELECT g, SUM(i / 3) FROM k GROUP BY g WITH ROLLUP LIMIT 2` |
| 0 | 1 | 1 | column definitions: extra no_default_value, extra part_key, extra pri_key, … | query/decided_by_keys: `SELECT id, COUNT(*) FROM cust GROUP BY id WITH ROLLUP` |
| 0 | 1 | 1 | column definitions: extra no_default_value, length of long, length of longlong, … | meta/show: `SELECT * FROM information_schema.statistics WHERE table_schema = 'test' ORDER BY index_name, seq_in_index` |
| 0 | 1 | 1 | column definitions: extra no_default_value, length of var_string, type null is var_string | ddl/programs: `SELECT * FROM information_schema.triggers WHERE trigger_schema = 'test' ORDER BY trigger_name` |
| 0 | 1 | 1 | column definitions: extra not_null, extra part_key, extra pri_key, … | query/made_once: `SELECT id, (SELECT MAX(b.id) FROM t b WHERE b.n = a.n) AS m FROM t a ORDER BY m DESC, id` |
| 0 | 1 | 1 | column definitions: extra not_null, length of longlong, length of var_string, … | query/rollup: `SELECT y, c, p, SUM(n), GROUPING(y), GROUPING(c), GROUPING(p), GROUPING(y, c, p) FROM s GROUP BY y, c, p WITH ` |
| 0 | 1 | 1 | column definitions: extra part_key, extra pri_key, table | query/decided_by_keys: `SELECT * FROM sums ORDER BY id` |
| 0 | 1 | 1 | column definitions: extra part_key, extra unique_key, no num | query/decided_by_keys: `SELECT y.code, y.name FROM city y JOIN ord o ON o.id = y.code GROUP BY y.code ORDER BY 1` |
| 0 | 1 | 1 | column definitions: extra unique_key, no pri_key | ddl/numbers_go_back: `SELECT * FROM n19` |
| 0 | 1 | 1 | column definitions: length of float, length of var_string | types/floats_handed_on: `SELECT a, b, d, CONCAT(a), CONCAT(b), CONCAT(c), h FROM c ORDER BY c` |
| 0 | 1 | 1 | column definitions: length of longlong, no binary | types/json_table: `SELECT JSON_VALUE('{"a": "7"}', '$.a'), JSON_VALUE('{"a": "7"}', '$.a' RETURNING UNSIGNED), JSON_VALUE('{"a": ` |
| 0 | 1 | 1 | column definitions: length of var_string, no binary, table | query/rollup: `SELECT y, c, SUM(n), COUNT(*), SUM(d) FROM s GROUP BY y, c WITH ROLLUP` |
| 0 | 1 | 1 | column definitions: length of var_string, no no_default_value, type long is longlong | meta/show: `SHOW CHARACTER SET LIKE 'utf8%'` |
| 0 | 1 | 1 | column definitions: length of var_string, type var_string is blob | types/small_numbers_as_texts: `SELECT CAST(g AS CHAR), CONCAT(g, ''), CAST(g + 0 AS CHAR), CONCAT(CAST(g AS DOUBLE)), CONCAT(CAST(f / 1e300 A` |
| 0 | 1 | 1 | column definitions: no binary | types/json_table: `SELECT JSON_VALUE('{"a": 7}', '$.b' ERROR ON EMPTY)` |
| 0 | 1 | 1 | column definitions: type long is longlong, type long_blob is blob | ddl/handlers: `CALL diag()` |
| 0 | 1 | 1 | column definitions: type long_blob is blob, type medium_blob is blob | session/prepared_forms: `SELECT GROUP_CONCAT(id ORDER BY id SEPARATOR ',') a, CONCAT_WS(?, 1, 2) b FROM t` |
| 0 | 1 | 1 | column definitions: type longlong is long | query/made_once: `SELECT DISTINCT (SELECT MAX(b.id) FROM t b WHERE b.n = a.n) AS m FROM t a ORDER BY m` |
| 0 | 1 | 1 | column definitions: type medium_blob is var_string | session/prepared_forms: `SELECT DATE_FORMAT('2024-02-09', ?) d` |
| 0 | 1 | 1 | column definitions: type newdecimal is longlong | types/numbers_into_tables: `EXECUTE q USING @v0` |
| 0 | 1 | 1 | column definitions: type null is var_string | meta/show: `SELECT * FROM information_schema.schemata WHERE schema_name = 'test'` |
| 0 | 1 | 1 | no error where MySQL has 1062 | types/words_by_length: `INSERT INTO p SELECT id + 10, 1 FROM w WHERE t = 2` |
| 0 | 1 | 1 | no error where MySQL has 1064 | ddl/fulltext: `SELECT id FROM f WHERE MATCH (title, body) AGAINST ('+' IN BOOLEAN MODE)` |
| 0 | 1 | 1 | no error where MySQL has 1137 | basic/temporary: `SELECT a.id FROM t a JOIN t b ON a.id = b.id` |
| 0 | 1 | 1 | no error where MySQL has 1243 | review/refused_sent: `EXECUTE p USING @null` |
| 0 | 1 | 1 | no error where MySQL has 1365 | review/refused_sent: `PREPARE p FROM 'DELETE FROM t WHERE t.u BETWEEN 1/0 AND ?'` |
| 0 | 1 | 1 | no error where MySQL has 1396 | ddl/users: `CREATE USER 'bob'@'%'` |
| 0 | 1 | 1 | no error where MySQL has 1478 | ddl/alter: `ALTER TABLE tt ENGINE = MyISAM` |
| 0 | 1 | 1 | no error where MySQL has 1690 | review/refused: `DELETE FROM t WHERE t.ti NOT BETWEEN t.i AND (t.i + t.u)` |
| 0 | 1 | 1 | no error where MySQL has 3141 | types/json_table: `SELECT * FROM JSON_TABLE('{bad', '$' COLUMNS (a INT PATH '$')) t` |

## Scripts

Applications: 3237 of 3309 answers right (399 of them with other column definitions). Areas: 45576 of 49050 answers right (3015 of them with other column definitions).

## Before it is switched on

What applications meet first comes first (`before_on.txt`).

| still wrong | of | what | asked by |
| ---: | ---: | --- | --- |
| 8 | 29 | an index over a JSON array (CAST ... AS UNSIGNED ARRAY): refused, with an error that says so | types/json |

### What the applications' wrong answers are

```text
The applications' answers that differ in more than a column's description, sorted by hand on 2026-12-27 (87 of 2,870 on c3e52b5f0a; the
26 of ours among them were corrected after that and are left out here). None of them is an application's own data.

26  estimates: rows, sizes and cardinalities in SHOW INDEX, SHOW TABLE STATUS and information_schema. MySQL's are often far off themselves
12  on purpose: `mysql` and `sys` aren't listed among the databases, so that a dump of all of them doesn't take the accounts along
 5  on purpose: the accounts and the rights of the user who asks are other ones
 3  on purpose: @@license is Apache-2.0, @@performance_schema is OFF
 2  on purpose: CONVERT_TZ knows the zones by name, which a fresh MySQL hasn't loaded
 2  on purpose: SHOW ENGINES has InnoDB alone
 2  on purpose: LOCK TABLES of a view whose definer is gone works, where MySQL refuses with 1449
 4  not built: 11 of 41 character sets (big5, cp932, eucjpms, euckr, gb18030, gb2312, gbk, sjis, swe7, tis620, ujis) and 198 of 287
    collations, in the lists that phpMyAdmin reads
 1  not built: the texts of HELP
 2  form: SHOW CREATE TABLE's columns are called binary when character_set_results is
 1  form: the text of EXPLAIN for a row that isn't there
 1  form: a foreign key's index, made anew, is listed in another order
```

### The programs themselves, on roll mysql

```text
2026-12-27, engine of 909cf48a7c, on the example `serve` (debug build) with the normal stack: it lived through all of these, and
through derived tables 250 deep.

Django                  works
SQLAlchemy              works
Drizzle                 works
Prisma                  works
TypeORM                 works
knex, Sequelize         works
GORM                    works
Rails (Active Record)   works
Laravel                 works
WordPress               works
WooCommerce, Yoast SEO, Redirection, WP Statistics (engine of fe6ca3e438)
                        work: the same output as on MySQL, line by line
Hibernate 7.4           works (engine of fe6ca3e438), with statements as texts and prepared on the server
phpMyAdmin              works; 17 of 26 pages say the same as on MySQL, all those of a database or table among them. The 8 about the
                        server list what each has, such as its own users, engines and variables. The export
                        page wasn't tested: the script's request fails on MySQL too
mysqldump, mysql, ...   run to their end without an error
Metabase                works: the same output as on MySQL, line by line (sync, field scans, 16 questions). Without TLS, which the example
                        server doesn't have

go-sql-driver           runs through, the same but for the metadata of `?`
mysql2                  runs through, the same but for 1049 where MySQL has 1044
PyMySQL                 runs through, but for LOAD DATA, which isn't supported
mysql-connector-python  runs through, with libmysqlclient and without
MySQL Connector/J       runs through, 20 lines differ
```

### Random queries

```text
2026-12-30, main at 8b9756fcd8 with the repair for tables without a key. A third of the random tables has no key now, or only one that takes
several NULLs, and rows that are there twice. Seeds from 3051000 to 3063000, prepared from 3071000, a shop's from 3081000: 5,167 statements, 619 of
them writes, 22 differ, all of kinds that are below. No index disagreed with its table. Without the repair the seeds 3051000, 3052000 and 3053000
find it after two seconds, and ten times in three minutes: SELECT DISTINCT showed rows twice.

2026-12-29, engine of 7211475300 (seeds from 3011000 to 3013000, a shop's from 3021000 to 3023000): 8,365 statements over random schemas, 1,135 of
them writes, 19 differ. Prepared, with parameters (3031000 to 3033000): 3,228 statements, 322 of them writes, 19 differ. Words in the languages'
collations (3041000 to 3043000): 15,023 statements, 1,794 of them writes, one differs. No index disagreed with its table.
Found, and repaired since: BETWEEN with a day there isn't and a number found other rows; the name of a sent value in parentheses; columns that a GROUP
BY decides through a join or a condition were refused.

2026-12-29, engine of f2ac84b449 (seeds from 3001000, 3002000 and 3003000): 5,848 statements over random schemas, 811 of them writes, 12 differ.
Prepared, with parameters (3006000 to 3008000): 979 statements, 126 of them writes, 8 differ. No index disagreed with its table. 300,000 rows of 40
columns through mysqldump: loaded, summed and dumped again, all the same.

2026-12-28, engine of 909cf48a7c (seeds from 191000, 192000 and 193000) and of fe6ca3e438 (199000, 200000, 201000): 16,527 statements over random
schemas, customers' and anything the grammar allows, 2,368 of them writes. 39 differ (0.2%); 47 more aren't counted, as MySQL answers them
differently itself. After every write all tables are compared, and each index of ours with its table: no index disagreed.
None of the 39 is a wrong row of ours. They are, one by one or as a kind, below or in docs/mysql: which rows a SELECT ... FOR UPDATE locks,
which collation error is said, how many decimals are shown, and errors of a constant that is no number or date.

Each query prepared, its literals as parameters (ROLL_RANDOM_PARAMS), 909cf48a7c: 5,066 statements, 838 of them writes, 11 differ. One of
three runs was cut off by its time and isn't counted. Found: the number 0 beside a DATE or DATETIME.
Words in the languages' collations, 909cf48a7c: 7,174 statements over 103 collations, 830 of them writes; one differs, a FIND_IN_SET as below.
The scripts with their literals as parameters (ROLL_COMPAT=params), 909cf48a7c: 2,940 statements; 22 differ with numbers as texts, 19 as integers.

Known, and left as they are (whoever finds them again needn't report them):
  - IF or CASE between a BIT and a number: MySQL sends the raw bytes and calls them DECIMAL, ours sends the number, which a client can read.
  - IF(1, y, 0.5) with the YEAR 0: 0000 there, 0 here.
  - How many decimals are shown: SELECT 'a' UNION ALL SELECT 1/3 has 0.33333 there and 0.3333 here; IF(1, i, d) with an integer i, where one
    row is read by its key.
  - c IN (1, 100, n) and CASE c WHEN n with c = -1 and an unsigned n = 18446744073709551615: true there, false here and in every other form.
  - An integer key beside 0.5 in an outer join (0.5 = t.id) finds the row 1 there.
  - A constant that is no number in a list (i IN (1, NULL, 'x')) of a statement that changes rows: which rows get as far as it, and so the error
    1292, seems to change with an index there. Here it's the same with and without one.
  - A word in a TEXT column where a function wants a whole number, in a change: x | 0, x << 1, LEFT('abc', x), ELT(x, 'a', 'b') and
    '2024-01-01' + INTERVAL x DAY are 1292 here and done there. (Of a VARCHAR both refuse it.) Nothing is changed.
  - d BETWEEN '2024-02-30' AND '2024-02-29 12:00' of a DATE, both sent: with an index on d nothing there, and what is up to the end without
    one. Here always that. (query/date_ranges_sent)
  - GREATEST and LEAST of two DECIMALs that are equal but for their digits (0.00 and 0.000000): which of the two is stored in a text column.
  - The digits of a DECIMAL in a text column: a 0 that was calculated is a bare 0 there, and has those of its kind here where it comes from
    an aggregate, a derived table or a SELECT DISTINCT (MIN(COALESCE(n, 0)) too). Of a user variable: as a query shows it, here. Of a
    derived table with a LIMIT and of a UNION: as they show it, on both, but for a sent value's 30 zeros here. Of a FLOAT: 0.1 here, and
    0.10000000149011612 there. It is always the same number.
  - AVG(i / 3) with a GROUP BY, into a DOUBLE: 1.3333 there and 1.33333333 here. Without a GROUP BY both have the longer one.
  - IF(id = 1, ?, n) and CASE of a DECIMAL and a sent text that is no number, in a query: the text there, 0 here.
  - The year 0 of CAST(? AS YEAR) in a query: 0 there, 0000 here. CAST('1e2' AS YEAR) of a sent text: 2001 there, NULL here.
  - What is chosen with a sent value (COALESCE(n, ?)) is said to be NOT NULL here, in a query's columns and in a new table's; with an unsigned
    column and a whole number it is a BIGINT UNSIGNED here, and a DECIMAL(20,0) there. The values are the same.
  - How wide a chosen or calculated DOUBLE or DECIMAL is said to be, by one: a sign more there. And the flag `binary` of a UNION's columns.
  - No note 1265 where a quotient loses digits in a DECIMAL column of INSERT ... SELECT.
  - A DOUBLE that is too long for its text column is shortened there (1e10 in a VARCHAR(8) is 1e10). Here it's 1406 in strict mode, and cut
    without it: 10000000, another number (docs/mysql).
  - 1e-400 into a DECIMAL: 1366 there (1292 of a CAST), 0 here.
  - A number with a word after a blank ('5 x'), or a blank alone, in a VARCHAR(60) or VARBINARY(60) beside a number, in a change: done there,
    1292 here.
  - ts IN (0, 20240301) and ts BETWEEN 0 AND 20300101 of a TIMESTAMP: 0 is before all days there; here all of them are numbers then, and
    nothing is found. ts > 20400101 finds every row there in a query, and none here.
  - UPDATE k JOIN (SELECT id j, (SELECT AVG(n) FROM k o) x FROM k) s ... SET k.v = s.x: 1093 there, done here with the right values.
  - EXISTS and IN that compare a DECIMAL with a TEXT that holds a word, in a change (WHERE EXISTS (SELECT 1 FROM r WHERE r.n = k.x)): done here.
    There it hangs on the plan: 1366 where MySQL keeps the sub-select in a temporary table, and the same rows changed as here where it doesn't.
  - What a subquery finds of a quotient, beside a table of fewer than about 20 rows: all digits count there (DELETE ... WHERE v IN (SELECT i / 3 ...)),
    the ones that are shown here, as there with more rows. And a row that shows the same as the row before it gets that row's answer there, with
    NOT IN, OR and in the select list (docs/mysql, "Two quotients that show the same digits").
  - Dates and times written into numbers, in a change: DATE into INT, DATE and what a function gives as a TIME (TIME(t), TIMEDIFF) into BIT, DATE and TIME into
    YEAR, IF, IFNULL, COALESCE, LEAST and GREATEST
    of dates or times into a number, MAX of a SET into INT: refused there (1264, 1265, 1366, 1406), stored here as what they are.
  - Four more of these, in a change, refused there and stored here: '9999-12-31 23:59:59.999999' into a DATE by way of t + 0, CONCAT(t), NULLIF
    or JSON (1441; here 9999-12-31, and straight from the column both refuse it); IF and LEAST of two TIMEs with other decimals into a DATE or
    DATETIME (1292; here of today); a text '2024-02-29T10:00' into a TIME (1292; here 10:00:00); a DATETIME cast to JSON into a TIME (3156;
    here its time of day).
  - A quotient that a cursor fetches into a variable: 7.3333 there, 7.333333333 here, as with SELECT ... INTO on both.
  - A quotient in a text variable, parameter or result of a stored program (DECLARE x VARCHAR(60); SET x = i / 3), and in a trigger's NEW.x of a
    text column: 7.3333 here, 7.333333333 there. What goes on calculating with it (x * 3) has the shorter one, and so has what is stored of it.
    Number variables have all digits. To be repaired before anyone but roll's admins uses roll mysql.
  - SELECT ... ORDER BY born, id LIMIT 1 FOR SHARE with KEY (born DESC) locks every row here, so another connection's SKIP LOCKED finds none; there
    5 are left. To be repaired before anyone but roll's admins uses roll mysql.
  - An UPDATE of a row whose BEFORE UPDATE trigger deletes the row's parent, with ON DELETE CASCADE: 1452 here, done there, and the row is still
    shown afterwards though its parent is gone.
  - The result of a stored function weighs like a column in collations here, like a constant there: with another collation on the connection
    f() = 'a' is 1267 there and works here, and f() = c, with a column of a third collation, the other way round. So does c LIKE @x: 1267 there.
  - The average of a table that is asked for each row of a derived table (SELECT x FROM (SELECT (SELECT AVG(n) FROM k) x FROM k) s) into a text
    column: 4.250000000 there, 4.250000 here.
  - A JSON column into a YEAR: 2.5 is 2002 there and 2003 here, true is 2001 there and refused here.
  - A quotient's digits past those that are shown (0.333333333 for 0.3333), where MySQL's plan decides whether they count. These can find other rows:
    a join on one (t JOIN r ON t.c = r.a / r.b): mostly all digits here. A derived table that is kept, with DISTINCT, GROUP BY, UNION or LIMIT,
    joined with one that isn't: 0.3333 = 0.333333333 is false there, true here.
    And these store or show other digits: WHERE a = 1 GROUP BY id with an index on (a, b), and INSERT ... SELECT out of the table itself whose one
    row is found by a range (id BETWEEN 1 AND 1): all there, the shown ones here. By id = 3 both have all.
  - IF, CASE and COALESCE in a query show each value with its own decimals there, all with the same here: IF(x > 1, 3 / x, x) is 0.4138 there
    and 0.413793 here. Chosen beside a text, a quotient has all its digits there, the shown ones here, and compares so. A quotient of what they choose ends earlier there: COALESCE(q, 0.5) / 7 is 0.0714285710, here 0.0714285714.
  - optimizer_switch: derived_merge and derived_condition_pushdown aren't followed.
  - An ENUM or a SET IN the numbers of a subquery that is a UNION, or in a change with a LIMIT, where a DECIMAL column of it has an index: refused there
    with 1366, done here.
  - 1 BETWEEN 2 AND (...): the third value is evaluated there, not here.
  - HASH (ts) of a TIMESTAMP itself, and of CURDATE(), RAND() and the like: refused on both, with other codes.
  - NULLIF(f(), x) calls f twice there when the two differ, once here.
  - A range over an index of a column's first characters, in a collation that tells accents or case apart: MySQL misses rows with the index
    ('az' for a > 'áb' with KEY (a(1))), ours answers as MySQL does without it.
  - A Japanese text that begins with one of the marks ー ゝ ゞ ヽ ヾ: MySQL takes the text's last character for the one before the mark.
  - Warning 4096 for a separator too many in a date (a space at the end) is missing here; the value is the same.
  - DELETE c, p with a trigger on c that updates p: MySQL's 1442 hangs on which table it reads first, ours always says it.
  - FIND_IN_SET of a word with more bytes than the whole list is 0 there, though the word is in it: ('á', 'a'), but not ('á', 'a,b'). Here it's
    found (docs/mysql, "Better on purpose").
  - SELECT ... WHERE id IN (2, 5) ORDER BY id LIMIT 1 FOR UPDATE locks both rows here, one there. READ COMMITTED keeps rows locked that fail the
    rest of the condition.
  - x = ALL (SELECT CAST(...) ...) where no row passes the subquery's WHERE: 1264 there for a row that never gets through, here ALL of nothing.
  - EXISTS (SELECT DISTINCT c ... LIMIT 1 OFFSET 2), and the same with GROUP BY c: MySQL drops the DISTINCT or the GROUP BY and finds a third row
    where there are only two groups. Here there is none.
  - A job queue with one or a few jobs left (WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE): while a worker holds it, another connection's
    INSERT of a job waits here. There it depends on the index that the statistics choose: with KEY (state, prio) it waits too.
  - A prepared statement that is executed again with a value of another type: MySQL keeps the type of the first execution (SELECT ? with 10, then
    with 'x', is 0), here each execution has its own.
  - A parameter beside an integer (? + 1, IFNULL(?, id), n / ?) has an integer's type there, whatever the client sent; here it's a DOUBLE when the
    client sends one, as Node's driver does with every number. The values are the same, but n / ? is "0.9000" there and 0.9 here.
  - A text parameter '2.5' where a whole number belongs (INTERVAL ? DAY, LEFT(s, ?), ROUND(x, ?)): 3 there, 2 with a warning here.
  - A NULL parameter's COLLATION() is the connection's there, binary here.
  - 1264 of a CAST that is a column by itself says '(null)' here, where MySQL names the column.
  - SELECT MAX(e) FROM t of an ENUM with an index: the last by the member's position there, by its text here, as the manual says and as MySQL has
    it with a GROUP BY.
  - GREATEST(s, ?) of two texts that are equal but for case or accents: the last there, the first here.
  - LIMIT ? with the text '-1' (or one too large): all rows there, 1210 here.
  - NOT (NOT (x <> ANY (...))), and every other comparison with ANY or ALL under two NOTs: MySQL answers another question (7 = ALL of 0, 1, 5 is
    true there). Held against the logic of three values, 222 of its 3,840 answers are wrong and none of ours.
  - d BETWEEN ? AND '2023-12-31 23:59:59.6' of a DATE, prepared: MySQL rounds the end to the next day and finds that too; here it doesn't.
  - d = ? of a DATE or DATETIME, prepared, with '2024-02-30': MySQL finds the rows with NULL, here none is found.
  - d NOT IN (?, ?) of a DATE, prepared, with what is no date ('', '0', '2024') finds nothing on both. MySQL finds rows if the other value has a
    time of day ('2023-12-31 23:59:59.6'); here it stays nothing. Written into the text both find them.
  - SELECT COALESCE(e, NULL) r ... UNION SELECT NULL ORDER BY r of an ENUM or SET (IF and CASE beside NULL too): MySQL sorts by the member's
    position there, though it sorts the same expression as a text without the UNION. Here it's a text in both.
  - t BETWEEN 20240101 AND '2024-02-29 12:00:00.1226' of a DATETIME(3), a number and a text: MySQL rounds the end to the column's decimals and
    finds .123 too. With two texts it doesn't, and here never.
  - i = ? with the text '2.5' beside an INT: MySQL makes it 3 and finds 3. Here nothing is 2.5.
  - DATETIME(3) = NULLIF(itself, ...) is false there for a value with decimals, true here.
  - LIMIT ?, ROWS ? PRECEDING and NTILE(?) take a DOUBLE here (older versions of Node's driver send one); 1210 there.
  - CREATE TABLE ... SELECT ? with a text makes a VARCHAR here, a TEXT there. CREATE TABLE ... REPLACE SELECT says 1235 here.
  - 1e-320 beside a whole number counts as 0 here, and 2^64 as a DOUBLE as the largest BIGINT UNSIGNED. A BIGINT beside 9007199254740993e0 is
    compared exactly here, as DOUBLEs there.
  - INSERT IGNORE of several rows, a trigger sets a NOT NULL column of one to NULL: MySQL stops there without a word, leaves the rows after it out
    too and says that none was stored. Here 0 is stored with a warning, as IGNORE does it without a trigger. UPDATE IGNORE likewise.
```

| script | right | of | wrong columns only |
| --- | ---: | ---: | ---: |
| apps/django | 422 | 430 | 43 |
| apps/drizzle | 41 | 41 | 13 |
| apps/gorm | 81 | 81 | 6 |
| apps/hibernate | 428 | 440 | 36 |
| apps/jdbc | 90 | 95 | 16 |
| apps/laravel | 206 | 209 | 11 |
| apps/metabase | 81 | 82 | 25 |
| apps/nodeorms | 74 | 76 | 17 |
| apps/pma | 258 | 283 | 55 |
| apps/prisma | 188 | 188 | 21 |
| apps/rails | 120 | 124 | 16 |
| apps/sqlalchemy | 111 | 112 | 13 |
| apps/tools | 342 | 350 | 36 |
| apps/typeorm | 88 | 90 | 25 |
| apps/wordpress | 707 | 708 | 66 |
| basic/auto_increment | 40 | 40 | 0 |
| basic/calculated_defaults | 214 | 217 | 7 |
| basic/defaults | 37 | 40 | 1 |
| basic/given_numbers | 151 | 151 | 0 |
| basic/keys | 28 | 29 | 1 |
| basic/last_numbers | 93 | 96 | 3 |
| basic/null_on_duplicate | 78 | 82 | 8 |
| basic/prepared | 36 | 38 | 3 |
| basic/rows_without_a_value | 96 | 97 | 4 |
| basic/tables | 49 | 49 | 1 |
| basic/temporary | 44 | 47 | 3 |
| basic/writes | 47 | 50 | 0 |
| ddl/alter | 31 | 32 | 0 |
| ddl/columns_of_a_query | 86 | 89 | 0 |
| ddl/defaults_of_a_query | 286 | 289 | 1 |
| ddl/digits_of_generated | 38 | 40 | 0 |
| ddl/foreign_keys | 34 | 34 | 0 |
| ddl/fulltext | 27 | 30 | 1 |
| ddl/handlers | 81 | 81 | 5 |
| ddl/numbers_become_texts | 66 | 74 | 4 |
| ddl/numbers_go_back | 273 | 277 | 4 |
| ddl/partitions | 214 | 214 | 12 |
| ddl/partitions_by | 427 | 432 | 0 |
| ddl/partitions_fulltext | 18 | 18 | 0 |
| ddl/primary_key_and_its_column | 44 | 45 | 0 |
| ddl/programs | 32 | 34 | 4 |
| ddl/programs_more | 87 | 90 | 15 |
| ddl/refused_in_alter | 95 | 106 | 5 |
| ddl/routines | 143 | 144 | 10 |
| ddl/routines_prepared | 10 | 10 | 2 |
| ddl/texts_into_bits | 259 | 266 | 12 |
| ddl/texts_of_a_query | 32 | 32 | 0 |
| ddl/triggers | 120 | 121 | 1 |
| ddl/users | 21 | 23 | 0 |
| ddl/views | 21 | 21 | 1 |
| ddl/views_checked | 12 | 12 | 0 |
| ddl/views_write | 129 | 130 | 5 |
| ddl/wide_rows | 22 | 22 | 1 |
| meta/show | 35 | 41 | 24 |
| query/all_and_any_quotients | 4121 | 4485 | 12 |
| query/any_value | 17 | 17 | 8 |
| query/calculated_digits | 3088 | 3245 | 449 |
| query/calculated_digits_by_plan | 1560 | 1611 | 233 |
| query/calculated_digits_of_groups | 1745 | 1980 | 4 |
| query/calculated_digits_of_unions | 81 | 81 | 32 |
| query/chosen_digits | 682 | 698 | 145 |
| query/date_ranges_sent | 26 | 30 | 0 |
| query/day_of_a_query | 35 | 91 | 0 |
| query/days_that_are_none | 12 | 15 | 1 |
| query/decided_by_keys | 143 | 144 | 26 |
| query/distinct_in_subqueries | 63 | 63 | 21 |
| query/distinct_windows | 10 | 10 | 7 |
| query/enum_in_expressions | 24 | 24 | 7 |
| query/found_by_subqueries | 4017 | 4083 | 632 |
| query/frames_that_move | 62 | 62 | 0 |
| query/group_by_queries | 13 | 13 | 8 |
| query/groups | 24 | 25 | 12 |
| query/joins | 35 | 35 | 1 |
| query/like_by_collation | 30 | 30 | 0 |
| query/lists_and_loops | 346 | 377 | 24 |
| query/made_once | 56 | 60 | 14 |
| query/one_group | 28 | 28 | 8 |
| query/order | 32 | 32 | 2 |
| query/orphans | 154 | 154 | 0 |
| query/orphans_loose | 150 | 155 | 0 |
| query/pairs_in_subqueries | 36 | 36 | 14 |
| query/quotients_among_texts | 41 | 41 | 16 |
| query/rollup | 13 | 14 | 7 |
| query/sent_quotients | 2417 | 2463 | 11 |
| query/stops_early | 135 | 140 | 4 |
| query/subqueries | 40 | 40 | 8 |
| query/texts_as_keys | 720 | 735 | 119 |
| query/variables_row_by_row | 176 | 177 | 2 |
| query/with_changes | 23 | 23 | 0 |
| query/without_a_key | 19 | 19 | 6 |
| review/random_finds | 23 | 83 | 1 |
| review/refused | 129 | 162 | 1 |
| review/refused_heavy | 148 | 208 | 0 |
| review/refused_places | 122 | 160 | 0 |
| review/refused_sent | 69 | 88 | 1 |
| session/calc_found_rows | 74 | 74 | 1 |
| session/changes_refused | 593 | 645 | 0 |
| session/client_collations | 41 | 42 | 7 |
| session/counts | 88 | 88 | 5 |
| session/function_names | 37 | 48 | 1 |
| session/global_lock | 34 | 34 | 0 |
| session/grammars_names_in_quotes | 4 | 5 | 0 |
| session/into_many | 39 | 39 | 2 |
| session/locked_programs | 32 | 33 | 3 |
| session/old_in_programs | 36 | 41 | 3 |
| session/old_names | 86 | 86 | 11 |
| session/parameters | 20 | 22 | 2 |
| session/parameters_dates | 20 | 22 | 0 |
| session/parameters_exact | 21 | 21 | 2 |
| session/prepared_forms | 16 | 16 | 11 |
| session/prepared_makes_tables | 23 | 24 | 1 |
| session/processes | 29 | 31 | 2 |
| session/query_beside_numbers | 313 | 421 | 0 |
| session/read_as_times | 390 | 482 | 0 |
| session/refused_when_prepared | 46 | 46 | 0 |
| session/rows_refused | 38 | 41 | 0 |
| session/sent_into_lists | 65 | 65 | 0 |
| session/status | 20 | 21 | 1 |
| session/table_locks | 96 | 96 | 0 |
| session/times_refused | 192 | 201 | 0 |
| session/unasked | 236 | 237 | 63 |
| session/unreached | 334 | 365 | 0 |
| session/user_locks | 51 | 53 | 0 |
| session/variables_weigh | 826 | 826 | 1 |
| txn/changed_twice | 421 | 421 | 0 |
| txn/counted | 104 | 104 | 0 |
| txn/deadlock | 11 | 11 | 0 |
| txn/implicit | 44 | 49 | 0 |
| txn/job_queue | 24 | 24 | 1 |
| txn/locks | 91 | 92 | 0 |
| txn/sessions | 50 | 50 | 0 |
| txn/snapshots | 452 | 470 | 6 |
| txn/unchanged | 291 | 291 | 0 |
| types/beside_timestamps | 817 | 921 | 0 |
| types/cast_as_binary | 21 | 21 | 2 |
| types/choices | 11 | 11 | 0 |
| types/chosen_dates | 566 | 889 | 188 |
| types/chosen_in_lists | 7 | 14 | 0 |
| types/collations | 37 | 38 | 1 |
| types/compare | 20 | 25 | 3 |
| types/dates | 114 | 114 | 0 |
| types/dates_into_numbers | 273 | 289 | 6 |
| types/dates_of_groups | 1084 | 1087 | 0 |
| types/dates_of_one_row | 1665 | 1665 | 0 |
| types/dates_on_the_way | 166 | 166 | 40 |
| types/digits_into_texts | 2474 | 2499 | 152 |
| types/digits_of_programs | 75 | 76 | 0 |
| types/doubles_between_two_texts | 30 | 32 | 5 |
| types/extremes_of_texts | 11 | 20 | 0 |
| types/floats_handed_on | 42 | 48 | 13 |
| types/functions | 19 | 22 | 3 |
| types/greatest_of_dates | 9 | 16 | 0 |
| types/greatest_of_equals | 15 | 15 | 0 |
| types/hex_beside | 22 | 23 | 0 |
| types/json | 21 | 29 | 13 |
| types/json_deep | 66 | 66 | 1 |
| types/json_table | 15 | 17 | 12 |
| types/least_of_no_dates | 25 | 157 | 0 |
| types/null_beside_unfit | 41 | 55 | 0 |
| types/numbers_beside_dates | 137 | 151 | 0 |
| types/numbers_into_tables | 857 | 857 | 77 |
| types/quotients_into_columns | 1170 | 1221 | 1 |
| types/refused_changes | 29 | 68 | 0 |
| types/rounded_to_their_digits | 13 | 14 | 0 |
| types/sent_and_stored | 96 | 100 | 9 |
| types/sent_bounds | 759 | 998 | 0 |
| types/small_numbers_as_texts | 83 | 83 | 17 |
| types/stored_and_looked_up | 942 | 1054 | 0 |
| types/stored_as_numbers | 853 | 861 | 18 |
| types/stored_casts | 100 | 100 | 6 |
| types/stored_dates | 229 | 229 | 0 |
| types/stored_numbers | 759 | 760 | 0 |
| types/stored_times | 122 | 122 | 0 |
| types/strict | 47 | 49 | 0 |
| types/texts_among_dates | 78 | 276 | 0 |
| types/too_long_for_a_packet | 17 | 17 | 1 |
| types/unfit_among_rows | 375 | 585 | 0 |
| types/words_by_length | 219 | 254 | 0 |
| types/words_of_every_length | 508 | 569 | 0 |
| types/year_and_texts | 23 | 27 | 0 |
| types/year_beside | 178 | 197 | 14 |
| types/year_pairs | 750 | 843 | 334 |
| types/zero_dates_loaded | 77 | 83 | 2 |
