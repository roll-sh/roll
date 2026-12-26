# roll mysql beside MySQL 8.4.13

Written by `ROLL_COMPAT=accept` (tests/compat.rs); don't edit it.

## What to do next

Wrong answers by cause, those that stop most applications (`sql/apps/`) first.

In capitals: rows that are wrong.

| applications | scripts | statements | cause | for example |
| ---: | ---: | ---: | --- | --- |
| 11 | 39 | 350 | column definitions: no part_key | apps/django: `SELECT `django_migrations`.`id`, `django_migrations`.`app`, `django_migrations`.`name`, `django_migrations`.`a` |
| 9 | 15 | 108 | answer: no warning 1287 | apps/django: `SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_it` |
| 8 | 21 | 70 | answer: VALUES | apps/django: `SELECT VERSION(), @@sql_mode, @@default_storage_engine, @@sql_auto_is_null, @@lower_case_table_names, CONVERT_` |
| 8 | 14 | 36 | answer: affected rows, id or info | apps/django: `CREATE INDEX `django_session_expire_date_a5c62663` ON `django_session` (`expire_date`)` |
| 7 | 9 | 25 | answer: no warning 1681 | apps/jdbc: `CREATE TABLE drivers_java.types (id INT AUTO_INCREMENT PRIMARY KEY, ti TINYINT, b1 TINYINT(1), sm SMALLINT, md` |
| 6 | 10 | 24 | column definitions: extra not_null, length of var_string | apps/metabase: `SELECT @@transaction_isolation` |
| 5 | 12 | 35 | answer: HOW MANY ROWS | apps/drizzle: `select * from INFORMATION_SCHEMA.STATISTICS WHERE INFORMATION_SCHEMA.STATISTICS.TABLE_SCHEMA = 'drizzle' and I` |
| 5 | 10 | 19 | column definitions: length of var_string | apps/django: `SELECT engine FROM information_schema.tables WHERE table_name = 'auth_permission' AND table_schema = DATABASE(` |
| 5 | 5 | 9 | column definitions: extra not_null, length of longlong | apps/jdbc: `SELECT @@session.transaction_read_only` |
| 4 | 6 | 22 | column definitions: length of var_string, type blob is var_string, type string is var_string | apps/nodeorms: `show columns from `k`` |
| 4 | 6 | 14 | column definitions: extra binary | apps/django: `(SELECT `shopapp_item`.`id` AS `id` FROM `shopapp_item`) UNION (SELECT `shopapp_tag`.`id` AS `id` FROM `shopap` |
| 4 | 4 | 26 | column definitions: charset | apps/jdbc: `SELECT TABLE_SCHEMA AS TABLE_CAT, NULL AS TABLE_SCHEM, TABLE_NAME, COLUMN_NAME, SEQ_IN_INDEX AS KEY_SEQ, 'PRIM` |
| 4 | 4 | 9 | column definitions: charset, extra not_null, length of var_string | apps/jdbc: `SELECT @@session.transaction_isolation` |
| 3 | 6 | 9 | column definitions: extra no_default_value | apps/django: `SELECT kc.`constraint_name`, kc.`column_name`, kc.`referenced_table_name`, kc.`referenced_column_name`, c.`con` |
| 3 | 5 | 31 | column definitions: extra binary, extra not_null, extra unsigned, … | apps/django: `SHOW INDEX FROM `shopapp_item`` |
| 3 | 5 | 14 | column definitions: extra binary, no num | apps/gorm: `SELECT age, count(*) as n, max(created_at) as m FROM `users` WHERE `users`.`deleted_at` IS NULL GROUP BY `age`` |
| 3 | 5 | 8 | column definitions: length of var_string, no binary, no no_default_value | apps/metabase: `SHOW TABLES` |
| 3 | 4 | 5 | 1054 42S22 Unknown column '…' in '…' | apps/django: `SELECT `shopapp_cat`.`id`, `shopapp_cat`.`name`, `shopapp_cat`.`up_id`, COUNT(`shopapp_item`.`id`) AS `n`, SUM` |
| 3 | 3 | 80 | column definitions: charset, no part_key | apps/laravel: `select * from `products` where (`price` > '0.6' or `sku` is null) and `products`.`deleted_at` is null order by` |
| 3 | 3 | 4 | column definitions: extra blob, extra no_default_value, length of blob, … | apps/drizzle: `select * from INFORMATION_SCHEMA.STATISTICS WHERE INFORMATION_SCHEMA.STATISTICS.TABLE_SCHEMA = 'drizzle' and I` |
| 3 | 3 | 3 | column definitions: extra binary, no auto_increment, no part_key, … | apps/drizzle: `with `sq` as (select `id` from `users`) select `id` from `sq`` |
| 2 | 4 | 7 | column definitions: charset, extra blob, length of json | apps/metabase: `SELECT CASE WHEN 50000 < LENGTH(CAST(`big`.`meta` AS CHAR)) THEN NULL ELSE `big`.`meta` END AS `meta` FROM `bi` |
| 2 | 4 | 7 | column definitions: length of var_string, no binary, no no_default_value, … | apps/sqlalchemy: `SHOW FULL TABLES FROM `sqlalchemy`` |
| 2 | 3 | 11 | 1235 42000 This version of MySQL doesn'…'this SHOW' | apps/metabase: `SHOW GRANTS FOR CURRENT_USER()` |
| 2 | 3 | 5 | column definitions: charset, extra blob, length of json, … | apps/drizzle: `select `posts`.`id`, `posts`.`user_id`, `posts`.`title`, `posts`.`body`, `posts`.`price`, `posts_user`.`data` ` |
| 2 | 3 | 5 | column definitions: extra no_default_value, length of blob, length of longlong, … | apps/gorm: `SELECT column_name, column_default, is_nullable = 'YES', data_type, character_maximum_length, column_type, col` |
| 2 | 3 | 4 | column definitions: no num | apps/django: `SELECT DISTINCT CAST(DATE_FORMAT(`shopapp_item`.`at`, '%Y-%m-01') AS DATE) AS `datefield` FROM `shopapp_item` ` |
| 2 | 2 | 30 | 1193 HY000 Unknown system variable '…' | apps/pma: `SET lc_messages = 'en_US'` |
| 2 | 2 | 15 | column definitions: extra auto_increment, extra pri_key | apps/rails: `SELECT DISTINCT `authors`.`id` FROM `authors` LEFT OUTER JOIN `books` ON `books`.`author_id` = `authors`.`id` ` |
| 2 | 2 | 5 | column definitions: charset, length of var_string, no binary, … | apps/pma: `SHOW TABLES LIKE 't'` |
| 2 | 2 | 4 | column definitions: extra not_null, length of longlong, length of var_string | apps/metabase: `SELECT @@max_allowed_packet,@@system_time_zone,@@time_zone,@@auto_increment_increment` |
| 2 | 2 | 3 | column definitions: extra auto_increment, extra multiple_key, extra pri_key | apps/django: `SELECT `auth_permission`.`id`, `auth_permission`.`name`, `auth_permission`.`content_type_id`, `auth_permission` |
| 2 | 2 | 3 | column definitions: length of blob, length of var_string | apps/jdbc: `SELECT TABLE_SCHEMA AS TABLE_CAT, NULL AS TABLE_SCHEM, TABLE_NAME, CASE WHEN TABLE_TYPE = 'BASE TABLE' THEN CA` |
| 2 | 2 | 3 | column definitions: type var_string is blob | apps/django: `SELECT table_name, table_type, table_comment FROM information_schema.tables WHERE table_schema = DATABASE()` |
| 1 | 6 | 6 | answer: columns' names or how many | apps/pma: `SHOW GRANTS` |
| 1 | 5 | 12 | column definitions: extra not_null | apps/tools: `select DATABASE(), USER() limit 1` |
| 1 | 5 | 6 | column definitions: extra no_default_value, length of blob, length of longlong | apps/drizzle: `select * from information_schema.columns where table_schema = 'drizzle' and table_name != '__drizzle_migration` |
| 1 | 4 | 7 | column definitions: length of blob, length of var_string, no blob, … | apps/tools: `SHOW FUNCTION STATUS WHERE Db = 'tools'` |
| 1 | 2 | 8 | 3065 42000 Expression #1 of ORDER BY clause is not in SELECT list, references column which is not in SELECT list; this is incompatible with DISTINCT | apps/wordpress: `SELECT DISTINCT t.term_id FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id INNER` |
| 1 | 2 | 5 | column definitions: extra blob, length of blob | apps/prisma: `SELECT TABLE_NAME AS view_name, VIEW_DEFINITION AS view_sql FROM INFORMATION_SCHEMA.VIEWS WHERE TABLE_SCHEMA =` |
| 1 | 2 | 5 | column definitions: length of var_string, no no_default_value, table | apps/tools: `SHOW VARIABLES LIKE 'gtid_mode'` |
| 1 | 2 | 4 | column definitions: charset, extra not_null | apps/pma: `SELECT CURRENT_USER()` |
| 1 | 2 | 4 | column definitions: extra binary, type long is longlong | apps/metabase: `-- Metabase:: userID: 1 queryType: MBQL queryHash: bec01d898788574c57c7b37aa8638927e445bf123c98db3a445abfd2ad0` |
| 1 | 2 | 3 | column definitions: extra binary, extra multiple_key | apps/wordpress: `SELECT comment_post_ID, COUNT(comment_ID) as num_comments FROM wp_comments WHERE comment_post_ID IN ( '6', '4'` |
| 1 | 2 | 3 | column definitions: extra blob, length of blob, length of var_string | apps/drizzle: `select * from INFORMATION_SCHEMA.VIEWS WHERE table_schema = 'drizzle'` |
| 1 | 2 | 3 | column definitions: extra not_null, type medium_blob is var_string | apps/tools: `CHECK TABLE `a`` |
| 1 | 2 | 2 | column definitions: charset, extra no_default_value, length of datetime, … | apps/pma: `SELECT `EVENT_SCHEMA` AS `Db`, `EVENT_NAME` AS `Name`, `DEFINER` AS `Definer`, `TIME_ZONE` AS `Time zone`, `EV` |
| 1 | 1 | 37 | answer: no warning 3135 | apps/wordpress: `SET SESSION sql_mode='NO_ZERO_IN_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION'` |
| 1 | 1 | 28 | column definitions: charset, length of var_string, no not_null, … | apps/wordpress: `SHOW FULL COLUMNS FROM `wp_options`` |
| 1 | 1 | 10 | column definitions: charset, length of var_string, type blob is var_string, … | apps/pma: `SHOW COLUMNS FROM `pma`.`c`` |
| 1 | 1 | 9 | 1049 42000 Unknown database '…' | apps/pma: `USE `mysql`` |
| 1 | 1 | 9 | column definitions: extra on_update_now, extra timestamp, no part_key | apps/typeorm: `SELECT `User`.`id` AS `User_id`, `User`.`age` AS `User_age`, `User`.`balance` AS `User_balance`, `User`.`kind`` |
| 1 | 1 | 6 | column definitions: length of var_string, no not_null, type blob is var_string, … | apps/tools: `show fields from `a`` |
| 1 | 1 | 4 | answer: extra warning 1051 | apps/tools: `DROP TABLE IF EXISTS `a`` |
| 1 | 1 | 4 | column definitions: charset, extra auto_increment, extra multiple_key, … | apps/wordpress: `SELECT wp_posts.* FROM wp_posts INNER JOIN wp_postmeta ON ( wp_posts.ID = wp_postmeta.post_id ) WHERE 1=1 AND ` |
| 1 | 1 | 4 | column definitions: charset, extra binary, extra not_null, … | apps/pma: `SHOW INDEXES FROM `pma`.`c`` |
| 1 | 1 | 4 | column definitions: charset, length of var_string, no no_default_value, … | apps/pma: `SHOW SESSION VARIABLES LIKE 'character_set_server'` |
| 1 | 1 | 3 | answer: extra warning 1305 | apps/tools: `/*!50106 DROP EVENT IF EXISTS `ev` */` |
| 1 | 1 | 3 | column definitions: charset, extra no_default_value, length of blob | apps/laravel: `select column_name as `name`, data_type as `type_name`, column_type as `type`, collation_name as `collation`, ` |
| 1 | 1 | 3 | column definitions: charset, extra no_default_value, type long is longlong, … | apps/laravel: `select index_name as `name`, group_concat(column_name order by seq_in_index) as `columns`, index_type as `type` |
| 1 | 1 | 3 | column definitions: extra binary, length of blob, no blob, … | apps/metabase: `SELECT `c`.`column_name` AS `name`, `c`.`ordinal_position` - 1 AS `database-position`, NULL AS `table-schema`,` |
| 1 | 1 | 2 | 1052 23000 Column '…' in order clause is ambiguous | apps/prisma: `SELECT tc.table_schema AS namespace, tc.table_name AS table_name, tc.constraint_name AS constraint_name, LOWER` |
| 1 | 1 | 2 | column definitions: charset, extra binary, extra no_default_value, … | apps/jdbc: `SELECT TABLE_SCHEMA, NULL, TABLE_NAME, COLUMN_NAME, CASE WHEN UPPER(DATA_TYPE) = 'DECIMAL' THEN 3 WHEN UPPER(D` |
| 1 | 1 | 2 | column definitions: charset, extra blob, extra no_default_value, … | apps/pma: `SELECT *, `COLUMN_NAME` AS `Field`, `COLUMN_TYPE` AS `Type`, `COLLATION_NAME` AS `Collation`, `IS_NULLABLE` AS` |
| 1 | 1 | 2 | column definitions: charset, extra no_default_value | apps/pma: `SELECT `PRIVILEGE_TYPE` FROM `INFORMATION_SCHEMA`.`USER_PRIVILEGES` WHERE GRANTEE='''pma''@''%''' AND PRIVILEG` |
| 1 | 1 | 2 | column definitions: charset, extra no_default_value, no part_key, … | apps/pma: `SELECT * FROM `mysql`.`user` WHERE `User` = 'django' AND `Host` = '%'` |
| 1 | 1 | 2 | column definitions: charset, extra no_default_value, type long is longlong | apps/jdbc: `SELECT DISTINCT A.REFERENCED_TABLE_SCHEMA AS PKTABLE_CAT, NULL AS PKTABLE_SCHEM, A.REFERENCED_TABLE_NAME AS PK` |
| 1 | 1 | 2 | column definitions: charset, length of longlong, no part_key | apps/wordpress: `SELECT t.*, tt.* FROM wp_terms AS t INNER JOIN wp_term_taxonomy AS tt ON t.term_id = tt.term_id WHERE t.term_i` |
| 1 | 1 | 2 | column definitions: charset, no no_default_value | apps/pma: `SELECT DISTINCT `PARTITION_NAME` FROM `information_schema`.`PARTITIONS` WHERE `TABLE_SCHEMA` = 'pma' AND `TABL` |
| 1 | 1 | 2 | column definitions: charset, type long is longlong | apps/pma: `SHOW WARNINGS` |
| 1 | 1 | 2 | column definitions: charset, type long_blob is blob | apps/laravel: `select kc.constraint_name as `name`, group_concat(kc.column_name order by kc.ordinal_position) as `columns`, k` |
| 1 | 1 | 2 | column definitions: extra auto_increment, extra multiple_key, extra pri_key, … | apps/django: `SELECT `shopapp_item`.`id`, `shopapp_item`.`cat_id`, `shopapp_item`.`sku`, `shopapp_item`.`price`, `shopapp_it` |
| 1 | 1 | 2 | column definitions: extra binary, extra no_default_value, length of blob, … | apps/jdbc: `SELECT SPECIFIC_SCHEMA AS FUNCTION_CAT, NULL AS FUNCTION_SCHEM, SPECIFIC_NAME AS FUNCTION_NAME, IFNULL(PARAMET` |
| 1 | 1 | 2 | column definitions: extra binary, length of blob, length of longlong, … | apps/typeorm: `SELECT * FROM `INFORMATION_SCHEMA`.`COLUMNS` WHERE `TABLE_SCHEMA` = 'typeorm' AND `TABLE_NAME` = 'user' UNION ` |
| 1 | 1 | 2 | column definitions: extra no_default_value, length of long | apps/gorm: `SELECT TABLE_NAME, COLUMN_NAME, INDEX_NAME, NON_UNIQUE FROM information_schema.STATISTICS WHERE TABLE_SCHEMA =` |
| 1 | 1 | 2 | column definitions: extra no_default_value, length of var_string | apps/rails: `SELECT fk.referenced_table_name AS 'to_table', fk.referenced_column_name AS 'primary_key', fk.column_name AS '` |
| 1 | 1 | 2 | column definitions: length of blob, length of longlong, no not_null | apps/tools: `SELECT DISTINCT TABLESPACE_NAME, FILE_NAME, LOGFILE_GROUP_NAME, EXTENT_SIZE, INITIAL_SIZE, ENGINE FROM INFORMA` |
| 1 | 1 | 2 | column definitions: length of blob, length of longlong, no not_null, … | apps/tools: `SELECT LOGFILE_GROUP_NAME, FILE_NAME, TOTAL_EXTENTS, INITIAL_SIZE, ENGINE, EXTRA FROM INFORMATION_SCHEMA.FILES` |
| 1 | 1 | 2 | column definitions: length of blob, length of var_string, no blob | apps/typeorm: `SELECT `TABLE_SCHEMA`, `TABLE_NAME`, `TABLE_COMMENT` FROM `INFORMATION_SCHEMA`.`TABLES` WHERE `TABLE_SCHEMA` =` |
| 1 | 1 | 2 | column definitions: length of blob, no part_key | apps/jdbc: `SELECT * FROM types WHERE id <> 3 ORDER BY id` |
| 1 | 1 | 2 | column definitions: length of blob, type long is longlong | apps/jdbc: `SELECT ROUTINE_SCHEMA AS PROCEDURE_CAT, NULL AS PROCEDURE_SCHEM, ROUTINE_NAME AS PROCEDURE_NAME, NULL AS RESER` |
| 1 | 1 | 2 | column definitions: length of longlong, length of var_string, no binary, … | apps/django: `SELECT column_name, data_type, character_maximum_length, numeric_precision, numeric_scale, extra, column_defau` |
| 1 | 1 | 2 | column definitions: no no_default_value | apps/django: `SELECT table_collation FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'shopap` |
| 1 | 1 | 2 | column definitions: no part_key, no timestamp | apps/nodeorms: `select * from `k` where `label` like 'a%' or `n` is null order by `id` asc limit 1` |
| 1 | 1 | 2 | no error where MySQL has 1449 | apps/tools: `LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */` |
| 1 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'HELP' | apps/tools: `help 'select'` |
| 1 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'SHOW INDEX ... WHERE' | apps/pma: `SHOW INDEXES FROM `pma`.`t` WHERE (Non_unique = 0)` |
| 1 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'sql_notes = 0' | apps/tools: `/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */` |
| 1 | 1 | 1 | answer: ORDER OF ROWS | apps/nodeorms: `SHOW INDEX FROM `Books`` |
| 1 | 1 | 1 | answer: extra warning 1292 | apps/rails: `SET NAMES utf8mb4, @@SESSION.sql_mode = CONCAT(CONCAT(@@sql_mode, ',STRICT_ALL_TABLES'), ',NO_AUTO_VALUE_ON_ZE` |
| 1 | 1 | 1 | column definitions: charset, extra binary | apps/laravel: `select kind, count(*) as n, avg(price) as a from `products` where `products`.`deleted_at` is null group by `ki` |
| 1 | 1 | 1 | column definitions: charset, extra binary, length of var_string | apps/laravel: `(select * from `users`) union (select * from `users` where `id` = 1)` |
| 1 | 1 | 1 | column definitions: charset, extra blob, length of blob, … | apps/pma: `SELECT `ROUTINE_SCHEMA` AS `Db`, `SPECIFIC_NAME` AS `Name`, `ROUTINE_TYPE` AS `Type`, `DEFINER` AS `Definer`, ` |
| 1 | 1 | 1 | column definitions: charset, length of datetime, no part_key | apps/metabase: `-- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: table-rows-sample databaseID: 1 SELECT `b` |
| 1 | 1 | 1 | column definitions: charset, length of string, length of var_string | apps/tools: `SHOW TRIGGERS LIKE 'a'` |
| 1 | 1 | 1 | column definitions: extra auto_increment, extra multiple_key, extra on_update_now, … | apps/typeorm: `SELECT `u`.`id` AS `u_id`, `u`.`email` AS `u_email`, `u`.`name` AS `u_name`, `u`.`age` AS `u_age`, `u`.`balanc` |
| 1 | 1 | 1 | column definitions: extra binary, extra not_null, length of var_string | apps/django: `SELECT ROW_NUMBER() OVER (PARTITION BY `shopapp_item`.`cat_id` ORDER BY `shopapp_item`.`price`) AS `r`, LOWER(` |
| 1 | 1 | 1 | column definitions: extra binary, length of longlong, length of var_string, … | apps/typeorm: `SELECT `s`.* FROM (SELECT * FROM `INFORMATION_SCHEMA`.`STATISTICS` WHERE `TABLE_SCHEMA` = 'typeorm' AND `TABLE` |
| 1 | 1 | 1 | column definitions: extra binary, length of var_string | apps/typeorm: `SELECT * FROM (SELECT * FROM `INFORMATION_SCHEMA`.`KEY_COLUMN_USAGE` `kcu` WHERE `kcu`.`TABLE_SCHEMA` = 'typeo` |
| 1 | 1 | 1 | column definitions: extra binary, length of var_string, no no_default_value | apps/typeorm: `SELECT * FROM (SELECT * FROM `INFORMATION_SCHEMA`.`KEY_COLUMN_USAGE` `kcu` WHERE `kcu`.`TABLE_SCHEMA` = 'typeo` |
| 1 | 1 | 1 | column definitions: extra binary, length of var_string, no no_default_value, … | apps/nodeorms: `SELECT `Author`.*, `Books`.`id` AS `Books.id`, `Books`.`title` AS `Books.title`, `Books`.`price` AS `Books.pri` |
| 1 | 1 | 1 | column definitions: extra blob, extra no_default_value, length of blob | apps/rails: `SELECT generation_expression FROM information_schema.columns WHERE table_schema = database() AND table_name = ` |
| 1 | 1 | 1 | column definitions: extra multiple_key | apps/django: `SELECT `auth_permission`.`content_type_id` AS `content_type`, `auth_permission`.`codename` AS `codename` FROM ` |
| 1 | 1 | 1 | column definitions: extra multiple_key, no part_key, no pri_key | apps/prisma: `SELECT `prisma`.`_PostToTag`.`A`, `prisma`.`_PostToTag`.`B` FROM `prisma`.`_PostToTag` WHERE `prisma`.`_PostTo` |
| 1 | 1 | 1 | column definitions: length of var_string, no no_default_value | apps/typeorm: `SELECT `kcu`.`TABLE_SCHEMA`, `kcu`.`TABLE_NAME`, `kcu`.`CONSTRAINT_NAME`, `kcu`.`COLUMN_NAME`, `kcu`.`REFERENC` |
| 1 | 1 | 1 | column definitions: length of var_string, type var_string is string | apps/typeorm: `SELECT `kcu`.`TABLE_SCHEMA`, `kcu`.`TABLE_NAME`, `kcu`.`CONSTRAINT_NAME`, `kcu`.`COLUMN_NAME`, `kcu`.`REFERENC` |
| 0 | 7 | 10 | column definitions: type long is longlong | ddl/handlers: `SHOW WARNINGS` |
| 0 | 5 | 8 | column definitions: type long_blob is blob | basic/prepared: `SELECT @x, @y` |
| 0 | 4 | 21 | 1146 42S02 Table '…' doesn'… | basic/defaults: `SHOW CREATE TABLE types` |
| 0 | 2 | 3 | 1582 42000 Incorrect parameter count in the call to native function '…' | session/user_locks: `SELECT GET_LOCK('a')` |
| 0 | 2 | 2 | 1062 23000 Duplicate entry '…' for key '…' | basic/keys: `UPDATE k SET a = a + 1` |
| 0 | 2 | 2 | 1235 42000 This version of MySQL doesn'…'DEFAULT() here' | basic/defaults: `INSERT INTO d (id, c, a, b) VALUES (2, 2, NULL, DEFAULT(b))` |
| 0 | 2 | 2 | 1235 42000 This version of MySQL doesn'…'functional indexes' | ddl/alter: `ALTER TABLE t ADD UNIQUE u (a), ADD INDEX (bb, cc DESC), ADD KEY f ((a + 1))` |
| 0 | 2 | 2 | column definitions: length of longlong | ddl/handlers: `CALL warn_q()` |
| 0 | 1 | 6 | column definitions: charset, extra blob, extra not_null, … | types/json: `SELECT JSON_OBJECT('b', 1, 'aa', 'x', 'c', NULL, 'd', 1.50, 'e', TRUE, 'f', DATE '2024-01-01', 'g', 1e0), JSON` |
| 0 | 1 | 5 | 1235 42000 This version of MySQL doesn'…'XA' | txn/implicit: `XA START 'x'` |
| 0 | 1 | 3 | 1100 HY000 Table '…' was not locked with LOCK TABLES | session/table_locks: `CREATE TEMPORARY TABLE tt (id INT)` |
| 0 | 1 | 3 | 1235 42000 This version of MySQL doesn'…'PARTITION BY' | ddl/partitions_fulltext: `CREATE TABLE p (id INT, d DATE, PRIMARY KEY (id, d)) PARTITION BY RANGE (YEAR(d)) (PARTITION p0 VALUES LESS TH` |
| 0 | 1 | 2 | 1205 HY000 Lock wait timeout exceeded; try restarting transaction | txn/locks: `INSERT INTO t VALUES (50, 50, 50)` |
| 0 | 1 | 2 | 1235 42000 This version of MySQL doesn'…'CREATE TEMPORARY TABLE' | basic/defaults: `CREATE TEMPORARY TABLE tmp (a INT)` |
| 0 | 1 | 2 | 1235 42000 This version of MySQL doesn'…'WITH ROLLUP' | query/groups: `SELECT COUNT(*) FROM g GROUP BY k WITH ROLLUP` |
| 0 | 1 | 2 | 3140 22032 Invalid JSON text: "Missing a name for object member." at position 1 in value for column '…'. | types/strict: `INSERT INTO s (j) VALUES ('{bad')` |
| 0 | 1 | 2 | answer: no warning 1585 | ddl/routines: `CREATE FUNCTION none() RETURNS INT BEGIN IF 0 THEN RETURN 1; END IF; END` |
| 0 | 1 | 2 | column definitions: extra not_null, type long_blob is blob | types/functions: `SELECT CONCAT('a', NULL), CONCAT_WS(',', 'a', NULL, 'b'), LENGTH('é'), CHAR_LENGTH('é'), UPPER('éa'), LOWER('É` |
| 0 | 1 | 2 | no error where MySQL has 1267 | types/collations: `SELECT COUNT(*) FROM c WHERE g = u` |
| 0 | 1 | 1 | 1048 23000 Column '…' cannot be null | basic/defaults: `INSERT IGNORE INTO d (id, c) VALUES (4, NULL)` |
| 0 | 1 | 1 | 1051 42S02 Unknown table '…' | ddl/triggers: `DROP TABLE pp, c` |
| 0 | 1 | 1 | 1064 42000 You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '…' at line 1 | basic/prepared: `PREPARE two FROM 'SELECT 1; SELECT 2'` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'CREATE TABLE ... IGNORE or REPLACE SELECT' | basic/writes: `CREATE TABLE z3 IGNORE AS SELECT 1 AS a, 2 AS a` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'DROP TEMPORARY TABLE' | basic/defaults: `DROP TEMPORARY TABLE d` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'FULLTEXT indexes' | ddl/partitions_fulltext: `CREATE TABLE f (id INT PRIMARY KEY, t VARCHAR(200), b TEXT, FULLTEXT KEY ft (t, b))` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'JSON_SCHEMA_VALID()' | types/json: `SELECT JSON_SCHEMA_VALID('{"type":"object","required":["a"]}', '{"b":1}')` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'JSON_STORAGE_SIZE()' | types/json: `SELECT JSON_PRETTY('{"a":[1,{"b":[]}],"c":{}}'), JSON_STORAGE_SIZE('{"a":1}')` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'JSON_TABLE' | types/json: `SELECT * FROM JSON_TABLE('[{"a":1,"b":[1,2]},{"a":"x"},{"b":[]}]', '$[*]' COLUMNS (i FOR ORDINALITY, a VARCHAR` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'JSON_VALUE' | types/json: `SELECT JSON_EXTRACT('{"a":1,"b":2}', '$.a', '$.b'), JSON_EXTRACT('[1]', '$[5]'), JSON_VALUE('{"a":"1.5"}', '$.` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'LOCK INSTANCE FOR BACKUP' | session/table_locks: `LOCK INSTANCE FOR BACKUP` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'PS_CURRENT_THREAD_ID()' | session/processes: `SELECT PS_CURRENT_THREAD_ID() = PS_THREAD_ID(CONNECTION_ID()), PS_THREAD_ID(0)` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'UNLOCK INSTANCE' | session/table_locks: `UNLOCK INSTANCE` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'an enabled event: this database sleeps while nobody uses it, and nothing would wake it for the event'…' | ddl/programs: `CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DELETE FROM l` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'renaming a table that foreign keys name' | ddl/triggers: `RENAME TABLE p TO pp` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'spatial types' | basic/defaults: `CREATE TABLE types (a INTEGER(11), b INT(5) ZEROFILL, c REAL, d NUMERIC, e DOUBLE PRECISION, f BOOL, g CHAR, h` |
| 0 | 1 | 1 | 1235 42000 This version of MySQL doesn'…'the table mysql.nope' | txn/locks: `SELECT * FROM mysql.nope` |
| 0 | 1 | 1 | 1265 01000 Data truncated for column '…' at row 2 | types/strict: `INSERT INTO s (ts) VALUES ('2024-01-01 10:20:30.4567'), ('2024-01-01T10:20:30Z')` |
| 0 | 1 | 1 | 1406 22001 Data too long for column '…' at row 1 | ddl/alter: `ALTER TABLE t CHANGE b bb VARCHAR(2)` |
| 0 | 1 | 1 | 1467 HY000 Failed to read auto-increment value from storage engine | basic/auto_increment: `INSERT INTO b VALUES (NULL)` |
| 0 | 1 | 1 | 1539 HY000 Unknown event '…' | ddl/programs: `DROP EVENT e` |
| 0 | 1 | 1 | 1568 25000 Transaction characteristics can'… | txn/implicit: `SET TRANSACTION ISOLATION LEVEL SERIALIZABLE` |
| 0 | 1 | 1 | 1701 HY000 Cannot truncate a table referenced in a foreign key constraint (`test`.`c`, CONSTRAINT `fk`) | ddl/foreign_keys: `TRUNCATE p` |
| 0 | 1 | 1 | 1747 HY000 PARTITION () clause on non partitioned table | ddl/partitions_fulltext: `SELECT * FROM p PARTITION (p1)` |
| 0 | 1 | 1 | 3105 HY000 The value specified for generated column '…' in table '…' is not allowed. | ddl/alter: `INSERT INTO t (id, a, cc, g) VALUES (9, 9, 9, 9)` |
| 0 | 1 | 1 | 3143 42000 Invalid JSON path expression. The error is around character position 0. | types/json: `SELECT JSON_EXTRACT('{"a":1}', 'a')` |
| 0 | 1 | 1 | 3691 HY000 Mismatched parenthesis in regular expression. | types/compare: `SELECT 'a' REGEXP '^A$', 'ab' RLIKE 'b', NULL REGEXP 'a', 'a' REGEXP '('` |
| 0 | 1 | 1 | answer: no warning 1235 | types/json: `SELECT d FROM j ORDER BY d, id` |
| 0 | 1 | 1 | answer: no warning 1292 | types/strict: `INSERT INTO s (dt) VALUES ('2024-02-29'), (20240301), ('24-3-2'), ('2024-03-03 10:00:00')` |
| 0 | 1 | 1 | answer: no warning 3720 | types/compare: `SELECT 'a' 'b', "x", 'it''s', 'tab\there', '\z', x'4142', 0x4142, b'01000001', N'n', _utf8mb4'x' COLLATE utf8m` |
| 0 | 1 | 1 | column definitions: charset, length of blob, length of timestamp, … | ddl/routines: `SHOW FUNCTION STATUS WHERE Db = 'test' AND Name = 's'` |
| 0 | 1 | 1 | column definitions: charset, length of date | ddl/routines: `CALL types()` |
| 0 | 1 | 1 | column definitions: charset, length of datetime, length of json | ddl/programs_more: `CALL types(1.239, 'y', 'text', '2020-01-02 03:04:05.6789', 'abc', 5, '{"a": 1}')` |
| 0 | 1 | 1 | column definitions: extra binary, extra pri_key | query/groups: `SELECT id, i, SUM(i) OVER (ORDER BY id), ROW_NUMBER() OVER (PARTITION BY k ORDER BY id), RANK() OVER w, LAG(i,` |
| 0 | 1 | 1 | column definitions: extra binary, extra pri_key, type longlong is long | query/groups: `SELECT id, SUM(i) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), FIRST_VALUE(id) OVER (PARTITION` |
| 0 | 1 | 1 | column definitions: extra binary, no part_key, table | query/subqueries: `SELECT * FROM (SELECT u, MAX(t) AS m FROM o GROUP BY u) d JOIN u ON u.id = d.u` |
| 0 | 1 | 1 | column definitions: extra no_default_value, length of blob, length of long, … | session/processes: `SELECT * FROM information_schema.PROCESSLIST WHERE USER = 'root' ORDER BY COMMAND` |
| 0 | 1 | 1 | column definitions: extra no_default_value, length of long, length of longlong, … | meta/show: `SELECT * FROM information_schema.statistics WHERE table_schema = 'test' ORDER BY index_name, seq_in_index` |
| 0 | 1 | 1 | column definitions: extra no_default_value, length of var_string, type null is var_string | ddl/programs: `SELECT * FROM information_schema.triggers WHERE trigger_schema = 'test' ORDER BY trigger_name` |
| 0 | 1 | 1 | column definitions: extra not_null, extra zerofill | types/functions: `SELECT YEAR('2024-02-09'), QUARTER('2024-05-01'), MONTHNAME('2024-05-01'), DAYNAME('2024-05-01'), DAYOFWEEK('2` |
| 0 | 1 | 1 | column definitions: extra not_null, length of longlong, length of var_string, … | types/functions: `SELECT UNIX_TIMESTAMP('2024-01-01 02:00:00'), FROM_UNIXTIME(0), FROM_UNIXTIME(1.5), FROM_UNIXTIME(1704067200, ` |
| 0 | 1 | 1 | column definitions: extra pri_key | ddl/routines: `SELECT id, f(id) AS d FROM t WHERE f(id) > 2 ORDER BY f(id) DESC` |
| 0 | 1 | 1 | column definitions: length of double, length of newdecimal | types/compare: `SELECT 1.0, 1.10, .5, 1e3, 1.5e-3, 1e100, 123456789012345678901234567890, -0, -0.0, 0x10 + 0` |
| 0 | 1 | 1 | column definitions: length of double, length of newdecimal, type long_blob is blob | ddl/programs_more: `SELECT @a, @s, @d, @f, @unset` |
| 0 | 1 | 1 | column definitions: length of double, no not_null | types/compare: `SELECT 1 + '1', '1' + '1', '1a' + 1, 1.5 + '1.5', 1 + NULL, -'5'` |
| 0 | 1 | 1 | column definitions: length of longlong, no not_null, no part_key | query/order: `SELECT id, a AS id2, -id AS id3 FROM o ORDER BY id3` |
| 0 | 1 | 1 | column definitions: length of var_string, no no_default_value, type long is longlong | meta/show: `SHOW CHARACTER SET LIKE 'utf8%'` |
| 0 | 1 | 1 | column definitions: length of var_string, no part_key, table | query/joins: `SELECT * FROM a, LATERAL (SELECT y FROM b WHERE b.a_id = a.id ORDER BY y DESC LIMIT 1) l` |
| 0 | 1 | 1 | column definitions: no not_null | query/subqueries: `SELECT (SELECT 1), (SELECT n FROM u WHERE id = 9)` |
| 0 | 1 | 1 | column definitions: no not_null, no part_key | basic/tables: `SELECT id, name AS n, id + 1 FROM t ORDER BY id DESC` |
| 0 | 1 | 1 | column definitions: no part_key, table | ddl/programs_more: `SELECT * FROM vf ORDER BY id` |
| 0 | 1 | 1 | column definitions: no part_key, type var_string is null | basic/prepared: `EXECUTE s USING @b, @n, @n` |
| 0 | 1 | 1 | column definitions: type long is longlong, type long_blob is blob | ddl/handlers: `CALL diag()` |
| 0 | 1 | 1 | column definitions: type medium_blob is blob | ddl/programs_more: `SELECT txt(), HEX(txt()), en(), en() + 0` |
| 0 | 1 | 1 | column definitions: type null is var_string | meta/show: `SELECT * FROM information_schema.schemata WHERE schema_name = 'test'` |
| 0 | 1 | 1 | no error where MySQL has 1054 | ddl/alter: `ALTER TABLE t RENAME COLUMN c TO cc, ALTER bb SET DEFAULT 'y', ALTER cc DROP DEFAULT` |
| 0 | 1 | 1 | no error where MySQL has 1093 | query/subqueries: `DELETE FROM u WHERE id IN (SELECT id FROM u WHERE id > 10)` |
| 0 | 1 | 1 | no error where MySQL has 1176 | query/order: `SELECT id FROM o FORCE INDEX (nope) WHERE a = 2` |
| 0 | 1 | 1 | no error where MySQL has 1412 | txn/locks: `SELECT k FROM t WHERE id = 30` |
| 0 | 1 | 1 | no error where MySQL has 1478 | ddl/alter: `ALTER TABLE tt ENGINE = MyISAM` |
| 0 | 1 | 1 | no error where MySQL has 3572 | txn/sessions: `SELECT * FROM t WHERE id = 5 FOR UPDATE NOWAIT` |

## Scripts

Applications: 2550 of 2870 answers right (611 of them with other column definitions). Areas: 1582 of 1747 answers right (313 of them with other column definitions).

### The programs themselves, on roll mysql

```text
2026-12-26, engine at 635886a3ba, on the example `serve` with RUST_MIN_STACK=256M. With the usual 2 MiB (debug build) the process
aborts on a duplicate key in EXECUTE, on phpMyAdmin's database list and on deep queries.

TypeORM                 works
knex, Sequelize         works
GORM                    works
Rails (Active Record)   works
Laravel                 works
phpMyAdmin              every page answers 200; what is on them wasn't looked at
WordPress               works but for tags: SELECT DISTINCT ... ORDER BY another column is 3065
mysqldump, mysql, ...   stop at triggers, SQL_NOTES=0, HELP
Django                  stops: HAVING with an aggregate of an unselected column is 1054
Drizzle                 stops: the same
SQLAlchemy              stops: the same
Prisma                  stops at `db push`: ORDER BY a select alias is 1052
Metabase                not run this time, not shown before: its driver asks about TLS, which the example server doesn't have (it works on MySQL)

go-sql-driver           the same but for the metadata of `?`
mysql2                  the same but for 1049 where MySQL has 1044
PyMySQL                 stops at CREATE TEMPORARY TABLE; mysql-connector-python comes after it
MySQL Connector/J       runs through, with and without server prepared statements and cursors: 10 of 340 lines differ
                        (a TEXT is a MEDIUMTEXT to it, index cardinality is 0, localhost)
```

| script | right | of | wrong columns only |
| --- | ---: | ---: | ---: |
| apps/django | 414 | 430 | 102 |
| apps/drizzle | 38 | 41 | 14 |
| apps/gorm | 74 | 81 | 17 |
| apps/jdbc | 89 | 95 | 23 |
| apps/laravel | 202 | 209 | 40 |
| apps/metabase | 80 | 82 | 28 |
| apps/nodeorms | 69 | 76 | 20 |
| apps/pma | 212 | 283 | 66 |
| apps/prisma | 178 | 188 | 19 |
| apps/rails | 114 | 124 | 33 |
| apps/sqlalchemy | 103 | 112 | 20 |
| apps/tools | 323 | 351 | 36 |
| apps/typeorm | 86 | 90 | 32 |
| apps/wordpress | 568 | 708 | 161 |
| basic/auto_increment | 36 | 40 | 5 |
| basic/defaults | 23 | 40 | 0 |
| basic/keys | 25 | 29 | 8 |
| basic/prepared | 31 | 38 | 3 |
| basic/tables | 49 | 49 | 6 |
| basic/writes | 39 | 50 | 6 |
| ddl/alter | 21 | 32 | 1 |
| ddl/foreign_keys | 33 | 34 | 2 |
| ddl/handlers | 81 | 81 | 6 |
| ddl/partitions_fulltext | 0 | 18 | 0 |
| ddl/programs | 32 | 34 | 5 |
| ddl/programs_more | 87 | 90 | 18 |
| ddl/routines | 142 | 144 | 15 |
| ddl/triggers | 115 | 121 | 9 |
| ddl/users | 15 | 23 | 0 |
| ddl/views | 21 | 21 | 3 |
| ddl/views_write | 128 | 130 | 10 |
| meta/show | 33 | 41 | 23 |
| query/groups | 23 | 25 | 13 |
| query/joins | 35 | 35 | 20 |
| query/order | 29 | 32 | 23 |
| query/subqueries | 38 | 40 | 22 |
| session/global_lock | 34 | 34 | 4 |
| session/processes | 30 | 31 | 6 |
| session/status | 20 | 21 | 6 |
| session/table_locks | 91 | 96 | 16 |
| session/user_locks | 51 | 53 | 0 |
| txn/deadlock | 11 | 11 | 1 |
| txn/implicit | 43 | 49 | 7 |
| txn/locks | 83 | 92 | 15 |
| txn/sessions | 47 | 50 | 6 |
| types/collations | 35 | 38 | 19 |
| types/compare | 19 | 25 | 6 |
| types/functions | 19 | 22 | 15 |
| types/json | 18 | 29 | 14 |
| types/strict | 45 | 49 | 0 |
