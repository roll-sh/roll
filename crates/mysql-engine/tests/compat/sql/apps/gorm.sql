CREATE DATABASE `gorm`;
s1: USE `gorm`;
s1: SET NAMES utf8mb4;
s1: SELECT VERSION();
s1: SELECT DATABASE();
s1: SELECT SCHEMA_NAME from Information_schema.SCHEMATA where SCHEMA_NAME LIKE 'gorm%' ORDER BY SCHEMA_NAME='gorm' DESC,SCHEMA_NAME limit 1;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT count(*) FROM information_schema.tables WHERE table_schema = 'gorm' AND table_name = 'users' AND table_type = 'BASE TABLE';
s1: CREATE TABLE `users` (`id` bigint unsigned AUTO_INCREMENT,`created_at` datetime(3) NULL,`updated_at` datetime(3) NULL,`deleted_at` datetime(3) NULL,`name` varchar(100),`email` varchar(190),`age` tinyint unsigned DEFAULT 18,`balance` double,`data` longblob,PRIMARY KEY (`id`),INDEX `idx_users_deleted_at` (`deleted_at`),INDEX `idx_name` (`name`),UNIQUE INDEX `idx_users_email` (`email`),CONSTRAINT `chk_users_age` CHECK (age >= 0));
s1: SELECT DATABASE();
s1: SELECT SCHEMA_NAME from Information_schema.SCHEMATA where SCHEMA_NAME LIKE 'gorm%' ORDER BY SCHEMA_NAME='gorm' DESC,SCHEMA_NAME limit 1;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT count(*) FROM information_schema.tables WHERE table_schema = 'gorm' AND table_name = 'tags' AND table_type = 'BASE TABLE';
s1: CREATE TABLE `tags` (`id` bigint unsigned AUTO_INCREMENT,`name` varchar(30),PRIMARY KEY (`id`),CONSTRAINT `uni_tags_name` UNIQUE (`name`));
s1: CREATE TABLE `user_tags` (`user_id` bigint unsigned,`tag_id` bigint unsigned,PRIMARY KEY (`user_id`,`tag_id`),CONSTRAINT `fk_user_tags_user` FOREIGN KEY (`user_id`) REFERENCES `users`(`id`),CONSTRAINT `fk_user_tags_tag` FOREIGN KEY (`tag_id`) REFERENCES `tags`(`id`));
s1: CREATE TABLE `orders` (`id` bigint unsigned AUTO_INCREMENT,`user_id` bigint unsigned,`total` decimal(10,2) COMMENT 'sum',`at` datetime(6) NULL,`note` varchar(50),PRIMARY KEY (`id`),INDEX `idx_orders_note` (`note`),CONSTRAINT `fk_users_orders` FOREIGN KEY (`user_id`) REFERENCES `users`(`id`));
s1: SELECT * FROM `users` LIMIT 1;
s1: SELECT column_name, column_default, is_nullable = 'YES', data_type, character_maximum_length, column_type, column_key, extra, column_comment, numeric_precision, numeric_scale , datetime_precision FROM information_schema.columns WHERE table_schema = 'gorm' AND table_name = 'users' ORDER BY ORDINAL_POSITION;
s1: SELECT
	TABLE_NAME,
	COLUMN_NAME,
	INDEX_NAME,
	NON_UNIQUE 
FROM
	information_schema.STATISTICS 
WHERE
	TABLE_SCHEMA = 'gorm' 
	AND TABLE_NAME = 'users' 
ORDER BY
	INDEX_NAME,
	SEQ_IN_INDEX;
s1: SELECT count(*) FROM INFORMATION_SCHEMA.table_constraints WHERE constraint_schema = 'gorm' AND table_name = 'users' AND constraint_name = 'uni_users_email';
s1: SELECT count(*) FROM information_schema.statistics WHERE table_schema = 'gorm' AND table_name = 'users' AND index_name = 'idx_users_email';
s1: SELECT count(*) FROM INFORMATION_SCHEMA.table_constraints WHERE constraint_schema = 'gorm' AND table_name = 'users' AND constraint_name = 'chk_users_age';
s1: SELECT count(*) FROM information_schema.statistics WHERE table_schema = 'gorm' AND table_name = 'users' AND index_name = 'idx_users_deleted_at';
s1: SELECT * FROM `tags` LIMIT 1;
s1: SELECT column_name, column_default, is_nullable = 'YES', data_type, character_maximum_length, column_type, column_key, extra, column_comment, numeric_precision, numeric_scale , datetime_precision FROM information_schema.columns WHERE table_schema = 'gorm' AND table_name = 'tags' ORDER BY ORDINAL_POSITION;
s1: SELECT
	TABLE_NAME,
	COLUMN_NAME,
	INDEX_NAME,
	NON_UNIQUE 
FROM
	information_schema.STATISTICS 
WHERE
	TABLE_SCHEMA = 'gorm' 
	AND TABLE_NAME = 'tags' 
ORDER BY
	INDEX_NAME,
	SEQ_IN_INDEX;
s1: SELECT * FROM `user_tags` LIMIT 1;
s1: SELECT * FROM `orders` LIMIT 1;
s1: SELECT * FROM `users` LIMIT 1;
s1: ALTER TABLE `users` MODIFY COLUMN `name` varchar(200) NOT NULL DEFAULT 'z';
s1: ALTER TABLE `users` ADD `nick` varchar(20);
s1: SELECT count(*) FROM INFORMATION_SCHEMA.columns WHERE table_schema = 'gorm' AND table_name = 'users' AND column_name = 'name';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s1: SELECT TABLE_NAME FROM information_schema.tables where TABLE_SCHEMA='gorm';
s1: ALTER TABLE `users` RENAME COLUMN `nick` TO `nn`;
s1: ALTER TABLE `users` DROP COLUMN `nn`;
s1: DROP INDEX `idx_orders_note` ON `orders`;
s1: CREATE INDEX `idx_orders_note` ON `orders`(`note`);
s1: START TRANSACTION;
s1: INSERT INTO `users` (`created_at`,`updated_at`,`deleted_at`,`name`,`email`,`age`,`balance`,`data`) VALUES ('2026-12-26 08:41:42.469','2026-12-26 08:41:42.469',NULL,'A','a@x.io',18,0,'\0?');
s1: INSERT INTO `orders` (`user_id`,`total`,`at`,`note`) VALUES (1,1.5,'1970-01-01',''),(1,2,'1970-01-01 00:00:09.000005','') ON DUPLICATE KEY UPDATE `user_id`=VALUES(`user_id`);
s1: INSERT INTO `tags` (`name`) VALUES ('x'),('y') ON DUPLICATE KEY UPDATE `id`=`id`;
s1: INSERT INTO `user_tags` (`user_id`,`tag_id`) VALUES (1,1),(1,2) ON DUPLICATE KEY UPDATE `user_id`=`user_id`;
s1: COMMIT;
s1: START TRANSACTION;
s1: INSERT INTO `users` (`created_at`,`updated_at`,`deleted_at`,`name`,`email`,`age`,`balance`,`data`) VALUES ('2026-12-26 08:41:42.479','2026-12-26 08:41:42.479',NULL,'B',NULL,18,0,NULL),('2026-12-26 08:41:42.479','2026-12-26 08:41:42.479',NULL,'C',NULL,18,0,NULL);
s1: INSERT INTO `users` (`created_at`,`updated_at`,`deleted_at`,`name`,`email`,`age`,`balance`,`data`) VALUES ('2026-12-26 08:41:42.481','2026-12-26 08:41:42.481',NULL,'D',NULL,18,0,NULL);
s1: COMMIT;
s1: SELECT * FROM `users` WHERE (name IN ('A','B') OR age > 90) AND `users`.`deleted_at` IS NULL ORDER BY id desc LIMIT 5;
s1: SELECT * FROM `orders` WHERE `orders`.`user_id` IN (2,1) AND total > 1;
s1: SELECT * FROM `user_tags` WHERE `user_tags`.`user_id` IN (2,1);
s1: SELECT * FROM `tags` WHERE `tags`.`id` IN (1,2);
s1: SELECT DISTINCT users.id,users.name FROM `users` JOIN orders ON orders.user_id = users.id WHERE `users`.`deleted_at` IS NULL;
s1: SELECT * FROM `users` WHERE `users`.`id` = 1 AND `users`.`deleted_at` IS NULL AND `users`.`id` = 1 ORDER BY `users`.`id` LIMIT 1;
s1: START TRANSACTION;
s1: UPDATE `users` SET `age`=age + 1,`name`='AA',`updated_at`='2026-12-26 08:41:43.273' WHERE `users`.`deleted_at` IS NULL AND `id` = 1;
s1: INSERT INTO `orders` (`user_id`,`total`,`at`,`note`,`id`) VALUES (1,1.5,'1970-01-01','',1),(1,2,'1970-01-01 00:00:09.000005','',2) ON DUPLICATE KEY UPDATE `user_id`=VALUES(`user_id`);
s1: INSERT INTO `tags` (`name`,`id`) VALUES ('x',1),('y',2) ON DUPLICATE KEY UPDATE `id`=`id`;
s1: INSERT INTO `user_tags` (`user_id`,`tag_id`) VALUES (1,1),(1,2) ON DUPLICATE KEY UPDATE `user_id`=`user_id`;
s1: COMMIT;
s1: START TRANSACTION;
s1: INSERT INTO `tags` (`name`,`id`) VALUES ('xx',1) ON DUPLICATE KEY UPDATE `name`=VALUES(`name`);
s1: COMMIT;
s1: START TRANSACTION;
s1: INSERT INTO `tags` (`name`) VALUES ('xx') ON DUPLICATE KEY UPDATE `id`=`id`;
s1: COMMIT;
s1: SELECT age, count(*) as n, max(created_at) as m FROM `users` WHERE `users`.`deleted_at` IS NULL GROUP BY `age` HAVING n > 0;
s1: START TRANSACTION;
s1: SELECT * FROM `users` WHERE `users`.`id` = 1 AND `users`.`deleted_at` IS NULL AND `users`.`id` = 1 ORDER BY `users`.`id` LIMIT 1 FOR UPDATE;
s1: SAVEPOINT sp4490742429765331854;
s1: UPDATE `users` SET `deleted_at`='2026-12-26 08:41:43.513' WHERE `users`.`id` = 2 AND `users`.`deleted_at` IS NULL;
s1: ROLLBACK TO SAVEPOINT sp4490742429765331854;
s1: DELETE FROM `user_tags` WHERE `user_tags`.`user_id` = 1;
s1: COMMIT;
s1: START TRANSACTION;
s1: UPDATE `users` SET `deleted_at`='2026-12-26 08:41:43.555' WHERE `users`.`id` = 3 AND `users`.`deleted_at` IS NULL;
s1: COMMIT;
s1: START TRANSACTION;
s1: DELETE FROM `users` WHERE deleted_at IS NOT NULL;
s1: COMMIT;
s1: SELECT count(*) FROM `users` WHERE `users`.`deleted_at` IS NULL;
s1: SET FOREIGN_KEY_CHECKS = 0;
s1: DROP TABLE IF EXISTS `user_tags` CASCADE;
s1: SET FOREIGN_KEY_CHECKS = 1;
