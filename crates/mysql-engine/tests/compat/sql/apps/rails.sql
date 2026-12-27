CREATE DATABASE `rails`;
s1: USE `rails`;
s1: SET NAMES utf8mb4,  @@SESSION.sql_mode = CONCAT(CONCAT(@@sql_mode, ',STRICT_ALL_TABLES'), ',NO_AUTO_VALUE_ON_ZERO'),  @@SESSION.wait_timeout = 2147483;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database() AND table_name = 'schema_migrations' AND table_name IN (SELECT table_name FROM information_schema.tables WHERE table_schema = database()) AND table_type = 'BASE TABLE';
s1: CREATE TABLE `schema_migrations` (`version` varchar(255) NOT NULL PRIMARY KEY);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database() AND table_name = 'ar_internal_metadata' AND table_name IN (SELECT table_name FROM information_schema.tables WHERE table_schema = database()) AND table_type = 'BASE TABLE';
s1: CREATE TABLE `ar_internal_metadata` (`key` varchar(255) NOT NULL PRIMARY KEY, `value` varchar(255), `created_at` datetime(6) NOT NULL, `updated_at` datetime(6) NOT NULL);
s1: SELECT * FROM `ar_internal_metadata` WHERE `ar_internal_metadata`.`key` = 'environment' ORDER BY `ar_internal_metadata`.`key` ASC LIMIT 1;
s1: INSERT INTO `ar_internal_metadata` (`key`, `value`, `created_at`, `updated_at`) VALUES ('environment', 'test', '2026-12-26 09:08:35.933021', '2026-12-26 09:08:35.933024');
s1: CREATE TABLE `authors` (`id` bigint NOT NULL AUTO_INCREMENT PRIMARY KEY, `name` varchar(100) NOT NULL, `books_count` int DEFAULT 0, `meta` json, `created_at` datetime(6) NOT NULL, `updated_at` datetime(6) NOT NULL);
s1: CREATE TABLE `books` (`id` bigint NOT NULL AUTO_INCREMENT PRIMARY KEY, `author_id` bigint, `title` varchar(255), `price` decimal(8,2) DEFAULT 0.0, `sold` boolean DEFAULT FALSE, `body` text, `raw` blob, `day` date, `at` datetime(6), `f` float(24), `big` bigint unsigned, `created_at` datetime(6) NOT NULL, `updated_at` datetime(6) NOT NULL, INDEX `index_books_on_author_id` (`author_id`), INDEX `ts` (`title`, `sold`), CONSTRAINT `fk_rails_53d51ce16a`
FOREIGN KEY (`author_id`)
  REFERENCES `authors` (`id`)
 ON DELETE CASCADE);
s1: CREATE UNIQUE INDEX `index_authors_on_name` ON `authors` (`name`);
s1: ALTER TABLE `books` ADD CONSTRAINT pos CHECK (price >= 0);
s1: INSERT INTO `schema_migrations` (`version`) VALUES ('1');
s1: ALTER TABLE `books` ADD `isbn` varchar(13) AFTER `title`;
s1: ALTER TABLE `books` RENAME COLUMN `body` TO `text`;
s1: SHOW KEYS FROM `books`;
s1: SHOW FULL FIELDS FROM `books`;
s1: ALTER TABLE `books` CHANGE `title` `title` varchar(300) DEFAULT NULL;
s1: SHOW FULL FIELDS FROM `books`;
s1: ALTER TABLE `books` ALTER COLUMN `price` SET DEFAULT 1.0;
s1: UPDATE `books` SET `isbn`='' WHERE `isbn` IS NULL;
s1: ALTER TABLE `books` CHANGE `isbn` `isbn` varchar(13) COLLATE utf8mb4_0900_ai_ci NOT NULL;
s1: ALTER TABLE `books` ALTER COLUMN `isbn` SET DEFAULT '';
s1: CREATE INDEX `index_books_on_day` ON `books` (`day` DESC);
s1: DROP INDEX `ts` ON `books`;
s1: ALTER TABLE `books` ADD `up` varchar(255) AS (upper(title)) STORED;
s1: RENAME TABLE `books` TO `volumes`;
s1: SHOW KEYS FROM `volumes`;
s1: ALTER TABLE `volumes` RENAME INDEX `index_books_on_author_id` TO `index_volumes_on_author_id`;
s1: ALTER TABLE `volumes` RENAME INDEX `index_books_on_day` TO `index_volumes_on_day`;
s1: RENAME TABLE `volumes` TO `books`;
s1: SHOW KEYS FROM `books`;
s1: ALTER TABLE `books` RENAME INDEX `index_volumes_on_author_id` TO `index_books_on_author_id`;
s1: ALTER TABLE `books` RENAME INDEX `index_volumes_on_day` TO `index_books_on_day`;
s1: INSERT INTO `schema_migrations` (`version`) VALUES ('2');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database();
s1: SELECT column_name
FROM information_schema.statistics
WHERE index_name = 'PRIMARY'
  AND table_schema = database()
  AND table_name = 'books'
ORDER BY seq_in_index;
s1: SHOW FULL FIELDS FROM `authors`;
s1: SELECT column_name
FROM information_schema.statistics
WHERE index_name = 'PRIMARY'
  AND table_schema = database()
  AND table_name = 'authors'
ORDER BY seq_in_index;
s1: BEGIN;
s1: SELECT 1 AS one FROM `authors` WHERE `authors`.`name` = 'A' LIMIT 1;
s1: INSERT INTO `authors` (`name`, `meta`, `created_at`, `updated_at`) VALUES ('A', '{\"k\":[1]}', '2026-12-26 09:08:38.090190', '2026-12-26 09:08:38.090190');
s1: INSERT INTO `books` (`author_id`, `title`, `price`, `raw`, `day`, `created_at`, `updated_at`) VALUES (1, 't1', 2.5, x'00ff', '2024-02-29', '2026-12-26 09:08:38.093179', '2026-12-26 09:08:38.093179');
s1: UPDATE `authors` SET `authors`.`books_count` = COALESCE(`authors`.`books_count`, 0) + 1 WHERE `authors`.`id` = 1;
s1: INSERT INTO `books` (`author_id`, `title`, `at`, `created_at`, `updated_at`) VALUES (1, 't2', '1970-01-01 00:00:00', '2026-12-26 09:08:38.099194', '2026-12-26 09:08:38.099194');
s1: UPDATE `authors` SET `authors`.`books_count` = COALESCE(`authors`.`books_count`, 0) + 1 WHERE `authors`.`id` = 1;
s1: COMMIT;
s1: BEGIN;
s1: SELECT 1 AS one FROM `authors` WHERE `authors`.`name` = 'B' LIMIT 1;
s1: INSERT INTO `authors` (`name`, `created_at`, `updated_at`) VALUES ('B', '2026-12-26 09:08:38.107139', '2026-12-26 09:08:38.107139');
s1: COMMIT;
s1: SELECT `authors`.* FROM `authors` WHERE `authors`.`name` IN ('A', 'B') ORDER BY `authors`.`id` DESC;
s1: SELECT `books`.* FROM `books` WHERE `books`.`author_id` IN (2, 1);
s1: SELECT DISTINCT `authors`.`id` FROM `authors` LEFT OUTER JOIN `books` ON `books`.`author_id` = `authors`.`id` WHERE `books`.`sold` = FALSE LIMIT 1;
s1: SELECT `authors`.`id` AS t0_r0, `authors`.`name` AS t0_r1, `authors`.`books_count` AS t0_r2, `authors`.`meta` AS t0_r3, `authors`.`created_at` AS t0_r4, `authors`.`updated_at` AS t0_r5, `books`.`id` AS t1_r0, `books`.`author_id` AS t1_r1, `books`.`title` AS t1_r2, `books`.`isbn` AS t1_r3, `books`.`price` AS t1_r4, `books`.`sold` AS t1_r5, `books`.`text` AS t1_r6, `books`.`raw` AS t1_r7, `books`.`day` AS t1_r8, `books`.`at` AS t1_r9, `books`.`f` AS t1_r10, `books`.`big` AS t1_r11, `books`.`created_at` AS t1_r12, `books`.`updated_at` AS t1_r13, `books`.`up` AS t1_r14 FROM `authors` LEFT OUTER JOIN `books` ON `books`.`author_id` = `authors`.`id` WHERE `books`.`sold` = FALSE AND `authors`.`id` = 1;
s1: SELECT COUNT(*) AS `count_all`, `authors`.`id` AS `authors_id` FROM `authors` INNER JOIN `books` ON `books`.`author_id` = `authors`.`id` GROUP BY `authors`.`id` HAVING (COUNT(*) > 1);
s1: SELECT `books`.`id`, `books`.`title` FROM `books` WHERE (`books`.`price` BETWEEN 1.0 AND 3.0 OR `books`.`title` IS NULL);
s1: SELECT AVG(`books`.`price`) FROM `books` WHERE (title LIKE 't%');
s1: SELECT SUM(`books`.`price`) FROM `books`;
s1: SELECT 1 AS one FROM `books` WHERE `books`.`title` = 't1' LIMIT 1;
s1: SELECT `books`.* FROM `books` WHERE `books`.`title` = 't2' LIMIT 1;
s1: BEGIN;
s1: UPDATE `books` SET `books`.`sold` = TRUE, `books`.`updated_at` = '2026-12-26 09:08:38.823638' WHERE `books`.`id` = 2;
s1: COMMIT;
s1: UPDATE `books` SET price = price + 1 WHERE `books`.`sold` = TRUE;
s1: INSERT INTO `books` (`title`,`author_id`,`created_at`,`updated_at`) VALUES ('i1', 1, CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)), ('i2', 1, CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)) AS `books_values` ON DUPLICATE KEY UPDATE `title`=`books`.`title`;
s1: INSERT INTO `authors` (`id`,`name`,`created_at`,`updated_at`) VALUES (1, 'AA', CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)), (9, 'Z', CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)) AS `authors_values` ON DUPLICATE KEY UPDATE updated_at=(CASE WHEN (`authors`.`name`<=>`authors_values`.`name`) THEN `authors`.updated_at ELSE CURRENT_TIMESTAMP(6) END),`name`=`authors_values`.`name`;
s1: SELECT `books`.`id` FROM `books` ORDER BY `books`.`id` ASC LIMIT 1 OFFSET 1;
s1: UPDATE `books` SET `books`.`updated_at` = '2026-12-26 09:08:38.869216' WHERE `books`.`id` <= 2;
s1: SELECT `books`.`id` FROM `books` WHERE `books`.`id` > 2 ORDER BY `books`.`id` ASC LIMIT 1 OFFSET 1;
s1: UPDATE `books` SET `books`.`updated_at` = '2026-12-26 09:08:38.886677' WHERE `books`.`id` > 2 AND `books`.`id` <= 4;
s1: SELECT `books`.`id` FROM `books` WHERE `books`.`id` > 4 ORDER BY `books`.`id` ASC LIMIT 1 OFFSET 1;
s1: SELECT `books`.`id` FROM `books` WHERE `books`.`id` > 4 ORDER BY `books`.`id` ASC LIMIT 2;
s1: SELECT `books`.* FROM `books` ORDER BY `books`.`id` ASC LIMIT 1000;
s1: SELECT `books`.* FROM `books` LEFT OUTER JOIN `authors` ON `authors`.`id` = `books`.`author_id` WHERE `authors`.`id` IS NULL;
s1: BEGIN;
s1: SELECT `authors`.* FROM `authors` WHERE `authors`.`id` = 1 LIMIT 1 FOR UPDATE;
s1: SAVEPOINT active_record_1;
s1: DELETE FROM `books`;
s1: ROLLBACK TO SAVEPOINT active_record_1;
s1: DELETE FROM `books` WHERE `books`.`id` = 1;
s1: UPDATE `authors` SET `authors`.`books_count` = COALESCE(`authors`.`books_count`, 0) - 1 WHERE `authors`.`id` = 1;
s1: COMMIT;
s1: SET TRANSACTION ISOLATION LEVEL READ COMMITTED;
s1: BEGIN;
s1: SELECT COUNT(*) FROM `authors`;
s1: COMMIT;
s1: INSERT INTO `authors` (`name`,`created_at`,`updated_at`) VALUES ('AA', CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)) AS `authors_values`;
s1: INSERT INTO `books` (`author_id`,`title`,`created_at`,`updated_at`) VALUES (777, 'x', CURRENT_TIMESTAMP(6), CURRENT_TIMESTAMP(6)) AS `books_values`;
s1: CREATE TABLE `pk2` (`a` int, `b` varchar(5), PRIMARY KEY (`a`, `b`));
s1: SELECT GET_LOCK('7', 0);
s1: SELECT RELEASE_LOCK('7');
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database() AND table_name = 'schema_migrations' AND table_name IN (SELECT table_name FROM information_schema.tables WHERE table_schema = database());
s1: SELECT `schema_migrations`.`version` FROM `schema_migrations` ORDER BY `schema_migrations`.`version` ASC;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database() AND table_type = 'BASE TABLE';
s1: SHOW FULL FIELDS FROM `authors`;
s1: SHOW CREATE TABLE `authors`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SHOW TABLE STATUS LIKE 'authors';
s1: SHOW KEYS FROM `authors`;
s1: SELECT cc.constraint_name AS 'name',
      cc.check_clause AS 'expression'
FROM information_schema.check_constraints cc
JOIN information_schema.table_constraints tc
USING (constraint_schema, constraint_name)
WHERE tc.table_schema = database()
  AND tc.table_name = 'authors'
  AND cc.constraint_schema = database();
s1: SHOW CREATE TABLE `books`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SHOW TABLE STATUS LIKE 'books';
s1: SELECT generation_expression FROM information_schema.columns WHERE table_schema = database()   AND table_name = 'books'   AND column_name = 'up';
s1: SELECT cc.constraint_name AS 'name',
      cc.check_clause AS 'expression'
FROM information_schema.check_constraints cc
JOIN information_schema.table_constraints tc
USING (constraint_schema, constraint_name)
WHERE tc.table_schema = database()
  AND tc.table_name = 'books'
  AND cc.constraint_schema = database();
s1: SHOW FULL FIELDS FROM `pk2`;
s1: SHOW CREATE TABLE `pk2`;
s1: SHOW KEYS FROM `pk2`;
s1: SELECT fk.referenced_table_name AS 'to_table',
       fk.referenced_column_name AS 'primary_key',
       fk.column_name AS 'column',
       fk.constraint_name AS 'name',
       fk.ordinal_position AS 'position',
       rc.update_rule AS 'on_update',
       rc.delete_rule AS 'on_delete'
FROM information_schema.referential_constraints rc
JOIN information_schema.key_column_usage fk
USING (constraint_schema, constraint_name)
WHERE fk.referenced_column_name IS NOT NULL
  AND fk.table_schema = database()
  AND fk.table_name = 'authors'
  AND rc.constraint_schema = database()
  AND rc.table_name = 'authors';
s1: SELECT fk.referenced_table_name AS 'to_table',
       fk.referenced_column_name AS 'primary_key',
       fk.column_name AS 'column',
       fk.constraint_name AS 'name',
       fk.ordinal_position AS 'position',
       rc.update_rule AS 'on_update',
       rc.delete_rule AS 'on_delete'
FROM information_schema.referential_constraints rc
JOIN information_schema.key_column_usage fk
USING (constraint_schema, constraint_name)
WHERE fk.referenced_column_name IS NOT NULL
  AND fk.table_schema = database()
  AND fk.table_name = 'books'
  AND rc.constraint_schema = database()
  AND rc.table_name = 'books';
s1: EXPLAIN SELECT `books`.* FROM `books` WHERE `books`.`id` = 1;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database() AND table_type = 'BASE TABLE';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT table_name FROM information_schema.tables WHERE table_schema = database();
s1: SHOW CREATE TABLE `books`;
s1: SELECT database();
s1: SELECT @@character_set_database;
s1: SELECT @@collation_database;
s1: SELECT @@sql_mode;
s1: SELECT @@FOREIGN_KEY_CHECKS;
s1: SET FOREIGN_KEY_CHECKS = 0;
s1: SELECT @@max_allowed_packet;
s1: TRUNCATE TABLE `books`;
s1: SET FOREIGN_KEY_CHECKS = 1;
s1: DROP TABLE `pk2`;
