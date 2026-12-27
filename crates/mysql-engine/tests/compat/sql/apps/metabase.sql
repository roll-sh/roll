CREATE DATABASE `metabase`;
s1: USE `metabase`;
s1: SET NAMES utf8mb4;
s1: CREATE TABLE people (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50), born DATE, city VARCHAR(30), active TINYINT(1), score DOUBLE);
s1: CREATE TABLE orders (id BIGINT PRIMARY KEY, person_id INT, total DECIMAL(10,2), at DATETIME, meta JSON, FOREIGN KEY (person_id) REFERENCES people (id));
s1: INSERT INTO people (name, born, city, active, score) VALUES ('A','1990-01-01','Rome',1,1.5),('B','1985-05-05','Oslo',0,2.5),('C',NULL,NULL,1,NULL);
s1: INSERT INTO orders VALUES (1,1,10.5,'2024-01-01 10:00:00','{"a": 1}'),(2,1,20,'2024-02-01 11:00:00',NULL),(3,2,5,'2024-02-15 12:00:00','{"a": 2}');
s1: CREATE VIEW big AS SELECT * FROM orders WHERE total > 6;
s2: USE `metabase`;
s2: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s2: SELECT @@max_allowed_packet,@@system_time_zone,@@time_zone,@@auto_increment_increment;
s2: SELECT 1;
s2 leaves;
s3: USE `metabase`;
s3: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s3: SELECT @@max_allowed_packet,@@system_time_zone,@@time_zone,@@auto_increment_increment;
s3: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s3 leaves;
s4: USE `metabase`;
s4: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s5: USE `metabase`;
s5: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s5: SELECT @@transaction_isolation;
s4: SELECT @@transaction_isolation;
s5: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s4: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s5: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
s4: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
s6: USE `metabase`;
s6: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s6: SELECT 1;
s6 leaves;
s7: USE `metabase`;
s7: set autocommit=1, sql_mode = concat(@@sql_mode,',STRICT_TRANS_TABLES');
s7: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s7 leaves;
s4: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s4: SELECT DATABASE();
s4: SHOW TABLES;
s4: SHOW GRANTS FOR CURRENT_USER();
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT TABLE_SCHEMA TABLE_CAT, NULL TABLE_SCHEM, TABLE_NAME, IF(TABLE_TYPE='BASE TABLE' or TABLE_TYPE='SYSTEM VERSIONED', 'TABLE', IF(TABLE_TYPE='TEMPORARY', 'LOCAL TEMPORARY', TABLE_TYPE)) as TABLE_TYPE, TABLE_COMMENT REMARKS, NULL TYPE_CAT, NULL TYPE_SCHEM, NULL TYPE_NAME, NULL SELF_REFERENCING_COL_NAME, NULL REF_GENERATION FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = database() AND  TABLE_TYPE IN ('BASE TABLE','SYSTEM VERSIONED','PARTITIONED TABLE','VIEW','FOREIGN TABLE','MATERIALIZED VIEW','EXTERNAL TABLE','DYNAMIC_TABLE') ORDER BY TABLE_TYPE, TABLE_SCHEMA, TABLE_NAME;
s5: SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;
s5: SELECT TRUE AS `_` FROM `orders` WHERE 1 <> 1 LIMIT 0;
s5: SELECT TRUE AS `_` FROM `people` WHERE 1 <> 1 LIMIT 0;
s5: SELECT TRUE AS `_` FROM `big` WHERE 1 <> 1 LIMIT 0;
s4: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
s5: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
s5: SELECT `c`.`column_name` AS `name`, `c`.`ordinal_position` - 1 AS `database-position`, NULL AS `table-schema`, `c`.`table_name` AS `table-name`, IF(`column_type` = 'tinyint(1)', 'BIT', UPPER(`c`.`data_type`)) AS `database-type`, `c`.`extra` = 'auto_increment' AS `database-is-auto-increment`, ((`column_default` IS NULL) OR (LOWER(`column_default`) = 'null')) AND (`is_nullable` = 'NO') AND NOT (`c`.`extra` = 'auto_increment') AS `database-required`, `c`.`column_key` = 'PRI' AS `pk?`, `is_nullable` = 'YES' AS `database-is-nullable`, IF(LOWER(`column_default`) = 'null', NULL, `column_default`) AS `database-default`, (`generation_expression` IS NOT NULL) AND (`generation_expression` <> '') AS `database-is-generated`, NULLIF(`c`.`column_comment`, '') AS `field-comment` FROM `information_schema`.`columns` AS `c` WHERE c.table_schema not in ('information_schema','performance_schema','sys','mysql') AND c.table_name not in ('innodb_table_stats', 'innodb_index_stats') AND (`c`.`table_schema` = 'metabase') ORDER BY `c`.`table_name` ASC, `c`.`ordinal_position` ASC;
s5: SELECT `c`.`column_name` AS `name`, `c`.`ordinal_position` - 1 AS `database-position`, NULL AS `table-schema`, `c`.`table_name` AS `table-name`, IF(`column_type` = 'tinyint(1)', 'BIT', UPPER(`c`.`data_type`)) AS `database-type`, `c`.`extra` = 'auto_increment' AS `database-is-auto-increment`, ((`column_default` IS NULL) OR (LOWER(`column_default`) = 'null')) AND (`is_nullable` = 'NO') AND NOT (`c`.`extra` = 'auto_increment') AS `database-required`, `c`.`column_key` = 'PRI' AS `pk?`, `is_nullable` = 'YES' AS `database-is-nullable`, IF(LOWER(`column_default`) = 'null', NULL, `column_default`) AS `database-default`, (`generation_expression` IS NOT NULL) AND (`generation_expression` <> '') AS `database-is-generated`, NULLIF(`c`.`column_comment`, '') AS `field-comment` FROM `information_schema`.`columns` AS `c` WHERE c.table_schema not in ('information_schema','performance_schema','sys','mysql') AND c.table_name not in ('innodb_table_stats', 'innodb_index_stats') AND (`c`.`table_schema` = 'metabase') AND (LOWER(`c`.`table_name`) IN ('big')) ORDER BY `c`.`table_name` ASC, `c`.`ordinal_position` ASC;
s5: SELECT A.TABLE_SCHEMA TABLE_CAT, NULL TABLE_SCHEM, A.TABLE_NAME, A.COLUMN_NAME, B.SEQ_IN_INDEX KEY_SEQ, B.INDEX_NAME PK_NAME  FROM INFORMATION_SCHEMA.COLUMNS A, INFORMATION_SCHEMA.STATISTICS B WHERE A.COLUMN_KEY in ('PRI','pri') AND B.INDEX_NAME='PRIMARY'  AND A.TABLE_SCHEMA = database() AND B.TABLE_SCHEMA = database() AND A.TABLE_NAME='big' AND B.TABLE_NAME='big' AND A.TABLE_SCHEMA = B.TABLE_SCHEMA AND A.TABLE_NAME = B.TABLE_NAME AND A.COLUMN_NAME = B.COLUMN_NAME ORDER BY A.COLUMN_NAME;
s5: SELECT CASE WHEN 50000 < LENGTH(CAST(`big`.`meta` AS CHAR)) THEN NULL ELSE `big`.`meta` END AS `meta` FROM `big` LIMIT 500;
s5: SELECT `c`.`column_name` AS `name`, `c`.`ordinal_position` - 1 AS `database-position`, NULL AS `table-schema`, `c`.`table_name` AS `table-name`, IF(`column_type` = 'tinyint(1)', 'BIT', UPPER(`c`.`data_type`)) AS `database-type`, `c`.`extra` = 'auto_increment' AS `database-is-auto-increment`, ((`column_default` IS NULL) OR (LOWER(`column_default`) = 'null')) AND (`is_nullable` = 'NO') AND NOT (`c`.`extra` = 'auto_increment') AS `database-required`, `c`.`column_key` = 'PRI' AS `pk?`, `is_nullable` = 'YES' AS `database-is-nullable`, IF(LOWER(`column_default`) = 'null', NULL, `column_default`) AS `database-default`, (`generation_expression` IS NOT NULL) AND (`generation_expression` <> '') AS `database-is-generated`, NULLIF(`c`.`column_comment`, '') AS `field-comment` FROM `information_schema`.`columns` AS `c` WHERE c.table_schema not in ('information_schema','performance_schema','sys','mysql') AND c.table_name not in ('innodb_table_stats', 'innodb_index_stats') AND (`c`.`table_schema` = 'metabase') AND (LOWER(`c`.`table_name`) IN ('orders')) ORDER BY `c`.`table_name` ASC, `c`.`ordinal_position` ASC;
s5: SELECT A.TABLE_SCHEMA TABLE_CAT, NULL TABLE_SCHEM, A.TABLE_NAME, A.COLUMN_NAME, B.SEQ_IN_INDEX KEY_SEQ, B.INDEX_NAME PK_NAME  FROM INFORMATION_SCHEMA.COLUMNS A, INFORMATION_SCHEMA.STATISTICS B WHERE A.COLUMN_KEY in ('PRI','pri') AND B.INDEX_NAME='PRIMARY'  AND A.TABLE_SCHEMA = database() AND B.TABLE_SCHEMA = database() AND A.TABLE_NAME='orders' AND B.TABLE_NAME='orders' AND A.TABLE_SCHEMA = B.TABLE_SCHEMA AND A.TABLE_NAME = B.TABLE_NAME AND A.COLUMN_NAME = B.COLUMN_NAME ORDER BY A.COLUMN_NAME;
s5: SELECT CASE WHEN 50000 < LENGTH(CAST(`orders`.`meta` AS CHAR)) THEN NULL ELSE `orders`.`meta` END AS `meta` FROM `orders` INNER JOIN ((SELECT `orders`.`id` FROM `orders` ORDER BY `orders`.`id` ASC LIMIT 250) UNION ALL (SELECT `orders`.`id` FROM `orders` ORDER BY `orders`.`id` DESC LIMIT 250)) AS `result` ON (`result`.`id` = `orders`.`id`);
s5: SELECT NULL AS `pk-table-schema`, `a`.`referenced_table_name` AS `pk-table-name`, `a`.`referenced_column_name` AS `pk-column-name`, NULL AS `fk-table-schema`, `a`.`table_name` AS `fk-table-name`, `a`.`column_name` AS `fk-column-name` FROM `information_schema`.`key_column_usage` AS `a` INNER JOIN `information_schema`.`table_constraints` AS `b` USING (`constraint_schema`, `constraint_name`, `table_name`) WHERE (`b`.`constraint_type` = 'FOREIGN KEY') AND (`a`.`referenced_table_schema` IS NOT NULL) ORDER BY `a`.`table_name` ASC;
s5: set @@SQL_SELECT_LIMIT=10000;
s5: -- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: table-rows-sample databaseID: 1
SELECT `big`.`id` AS `id`, (JSON_UNQUOTE(JSON_EXTRACT(`big`.`meta`, '$.\"a\"')) + 0.0) AS `meta → a`, `big`.`person_id` AS `person_id`, `big`.`total` AS `total`, `big`.`at` AS `at` FROM `big` LIMIT 10000;
s4: set @@SQL_SELECT_LIMIT=2000;
s4: -- Metabase:: userID: 1 queryType: MBQL queryHash: 2c665649651f9726f4e1b953cb3f541de229eee2d0b097c7b50a4464bdfeee60 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT `orders`.`id` AS `id`, (JSON_UNQUOTE(JSON_EXTRACT(`orders`.`meta`, '$.\"a\"')) + 0.0) AS `meta → a`, `orders`.`person_id` AS `person_id`, `orders`.`total` AS `total`, `orders`.`at` AS `at`, `orders`.`meta` AS `meta` FROM `orders` LIMIT 2000;
s5: -- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: table-rows-sample databaseID: 1
SELECT (JSON_UNQUOTE(JSON_EXTRACT(`orders`.`meta`, '$.\"a\"')) + 0.0) AS `meta → a`, `orders`.`person_id` AS `person_id`, `orders`.`total` AS `total`, `orders`.`at` AS `at` FROM `orders` LIMIT 10000;
s5: -- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: table-rows-sample databaseID: 1
SELECT SUBSTRING(`people`.`name`, 1, 1234) AS `substring1257`, `people`.`born` AS `born`, SUBSTRING(`people`.`city`, 1, 1234) AS `substring1258`, `people`.`active` AS `active`, `people`.`score` AS `score` FROM `people` LIMIT 10000;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: ed922fc5030deaaf7315482c4671ad0f70e1243d8ff9cc6efff7e0b87754f80b accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT CAST(STR_TO_DATE(CONCAT(DATE_FORMAT(`orders`.`at`, '%Y-%m'), '-01'), '%Y-%m-%d') AS datetime) AS `at`, COUNT(*) AS `count`, SUM(`orders`.`total`) AS `sum`, AVG(`orders`.`total`) AS `avg` FROM `orders` GROUP BY CAST(STR_TO_DATE(CONCAT(DATE_FORMAT(`orders`.`at`, '%Y-%m'), '-01'), '%Y-%m-%d') AS datetime) ORDER BY CAST(STR_TO_DATE(CONCAT(DATE_FORMAT(`orders`.`at`, '%Y-%m'), '-01'), '%Y-%m-%d') AS datetime) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: dc14cb716ac099c527d6043b1d1e1faceace7600343dead8dac8b7cdb847f7cf accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT `people__via__person_id`.`city` AS `people__via__person_id__city`, count(distinct `orders`.`person_id`) AS `count`, STDDEV_POP(`orders`.`total`) AS `stddev` FROM `orders` LEFT JOIN (SELECT `people`.`id` AS `id`, `people`.`name` AS `name`, `people`.`born` AS `born`, `people`.`city` AS `city`, `people`.`active` AS `active`, `people`.`score` AS `score` FROM `people`) AS `people__via__person_id` ON `orders`.`person_id` = `people__via__person_id`.`id` GROUP BY `people__via__person_id`.`city` ORDER BY `people__via__person_id`.`city` ASC;
s5: set @@SQL_SELECT_LIMIT=5;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 3859996d72c34624eafb5506588cc4cfe90454fabc94716361185c3275a9950a accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT `people`.`id` AS `id`, `people`.`name` AS `name`, `people`.`born` AS `born`, `people`.`city` AS `city`, `people`.`active` AS `active`, `people`.`score` AS `score` FROM `people` WHERE (LOWER(`people`.`name`) LIKE '%a%') AND (`people`.`born` IS NOT NULL) ORDER BY `people`.`score` DESC LIMIT 5;
s5: set @@SQL_SELECT_LIMIT=2000;
s5: set @@SQL_SELECT_LIMIT=10000;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: a01cfdfc46ddb22c4e0b7226efaada08a3d2b827c1c62f7cf1f37a1b838fd576 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT (FLOOR(((`orders`.`total` - 4.0) / 2.0)) * 2.0) + 4.0 AS `total`, COUNT(*) AS `count` FROM `orders` GROUP BY (FLOOR(((`orders`.`total` - 4.0) / 2.0)) * 2.0) + 4.0 ORDER BY (FLOOR(((`orders`.`total` - 4.0) / 2.0)) * 2.0) + 4.0 ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 5642cf7c0f8a54fe996d896466a6f9c28758ea8b4b68c9e02fd05ed73ea4bdac accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT CAST(DATE(`orders`.`at`) AS datetime) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY CAST(DATE(`orders`.`at`) AS datetime) ORDER BY CAST(DATE(`orders`.`at`) AS datetime) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: b8134d1b1d7127b53836f5ff2e6e57b2b21205a672110360d4f5d2acafe5aeb3 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT CAST(STR_TO_DATE(CONCAT(YEARWEEK(`orders`.`at`), ' Sunday'), '%X%V %W') AS datetime) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY CAST(STR_TO_DATE(CONCAT(YEARWEEK(`orders`.`at`), ' Sunday'), '%X%V %W') AS datetime) ORDER BY CAST(STR_TO_DATE(CONCAT(YEARWEEK(`orders`.`at`), ' Sunday'), '%X%V %W') AS datetime) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: b7a2cd636f39875df1fdb898abd827d91afafa5487c8a8b2ecf67d9504b43819 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT CAST(STR_TO_DATE(CONCAT(YEAR(`orders`.`at`), '-', (QUARTER(`orders`.`at`) * 3) - 2, '-01'), '%Y-%m-%d') AS datetime) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY CAST(STR_TO_DATE(CONCAT(YEAR(`orders`.`at`), '-', (QUARTER(`orders`.`at`) * 3) - 2, '-01'), '%Y-%m-%d') AS datetime) ORDER BY CAST(STR_TO_DATE(CONCAT(YEAR(`orders`.`at`), '-', (QUARTER(`orders`.`at`) * 3) - 2, '-01'), '%Y-%m-%d') AS datetime) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 42d1ec6af19f48313e799d21524c15cacdf8584f1d38e8893d65c0709ee31a6b accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT CAST(MAKEDATE(YEAR(`orders`.`at`), 1) AS datetime) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY CAST(MAKEDATE(YEAR(`orders`.`at`), 1) AS datetime) ORDER BY CAST(MAKEDATE(YEAR(`orders`.`at`), 1) AS datetime) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: bec01d898788574c57c7b37aa8638927e445bf123c98db3a445abfd2ad022a88 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT HOUR(`orders`.`at`) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY HOUR(`orders`.`at`) ORDER BY HOUR(`orders`.`at`) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 76511324ff01a7ec111b995aee6be0f1f19fc642ae59b2b3dc8fda2bc9727f2d accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT DAYOFWEEK(`orders`.`at`) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY DAYOFWEEK(`orders`.`at`) ORDER BY DAYOFWEEK(`orders`.`at`) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 94f3e84cb36dcc16538c2da838a9dc9812193576d617814fb6a4c6895e69bda7 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT MONTH(`orders`.`at`) AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY MONTH(`orders`.`at`) ORDER BY MONTH(`orders`.`at`) ASC;
s5: -- Metabase:: userID: 1 queryType: MBQL queryHash: 3ee32aa2ddaa7f17a47fdf74027df39909417dfed5e1cffd24095cb4f2f62e46 accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT STR_TO_DATE(DATE_FORMAT(`orders`.`at`, '%Y-%m-%d %H:%i'), '%Y-%m-%d %H:%i') AS `at`, COUNT(*) AS `count` FROM `orders` GROUP BY STR_TO_DATE(DATE_FORMAT(`orders`.`at`, '%Y-%m-%d %H:%i'), '%Y-%m-%d %H:%i') ORDER BY STR_TO_DATE(DATE_FORMAT(`orders`.`at`, '%Y-%m-%d %H:%i'), '%Y-%m-%d %H:%i') ASC;
s5: set @@SQL_SELECT_LIMIT=2000;
s5: -- Metabase:: userID: 1 queryType: native queryHash: 6701e7957b3e37ca77b27d08237bb8d5acc8ed1dd7553ac69abe5002931a345f accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe context: ad-hoc databaseID: 1
SELECT city, COUNT(*) FROM people GROUP BY city;
s5: set @@SQL_SELECT_LIMIT=1000;
s5: -- Metabase accountID: 6cb20b21-957d-4d05-b3c6-a682c96102fe databaseID: 1
SELECT `people`.`city` AS `city` FROM `people` GROUP BY `people`.`city` ORDER BY `people`.`city` ASC LIMIT 1000;
s5 leaves;
s4 leaves;
