SET  @@SESSION.sql_mode = CONCAT(CONCAT(@@sql_mode, ',STRICT_ALL_TABLES'), ',NO_AUTO_VALUE_ON_ZERO'),  @@SESSION.sql_auto_is_null = 0, @@SESSION.wait_timeout = 2147483
--;
SET  @@SESSION.sql_mode = CONCAT(@@sql_mode, ',STRICT_ALL_TABLES'),  @@SESSION.sql_auto_is_null = 0, @@SESSION.wait_timeout = 2147483, NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci
--;
CREATE TABLE `articles` (`id` bigint NOT NULL AUTO_INCREMENT PRIMARY KEY, `title` varchar(255), `body` text, `user_id` bigint NOT NULL, `created_at` datetime(6) NOT NULL, `updated_at` datetime(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6), `price` decimal(10,2) DEFAULT 0.0, `flag` tinyint(1) DEFAULT TRUE, INDEX `index_articles_on_user_id`  (`user_id`), 
CONSTRAINT `fk_rails_3d31dad1cc`
FOREIGN KEY (`user_id`)
  REFERENCES `users` (`id`)
)
--;
CREATE TABLE IF NOT EXISTS `schema_migrations` (`version` varchar(255) NOT NULL PRIMARY KEY)
--;
CREATE UNIQUE INDEX `index_users_on_email` USING btree ON `users` (`email`)
--;
CREATE  INDEX `i` ON `t` (`a`(10) DESC, (lower(`b`)))  ALGORITHM = INPLACE LOCK NONE COMMENT 'x'
--;
CREATE  INDEX `i` ON `t` (`a`(10) DESC, (lower(`b`)))  COMMENT 'x' ALGORITHM = INPLACE LOCK NONE
--;
ALTER TABLE `articles` ADD CONSTRAINT `price_check` CHECK (price > 0)
--;
ALTER TABLE `articles` DROP CONSTRAINT `price_check`, DROP FOREIGN KEY `fk`
--;
SELECT `articles`.* FROM `articles` WHERE `articles`.`id` = 1 LIMIT 1 /*action='show',controller='articles'*/
--;
SELECT 1 AS one FROM `users` WHERE `users`.`email` = BINARY 'a@b.c' AND `users`.`id` != 3 LIMIT 1
--;
SELECT `articles`.`id` AS t0_r0, `articles`.`title` AS t0_r1, `comments`.`id` AS t1_r0 FROM `articles` LEFT OUTER JOIN `comments` ON `comments`.`article_id` = `articles`.`id` WHERE (`comments`.`id` IS NOT NULL) ORDER BY `articles`.`id` DESC
--;
SELECT COUNT(DISTINCT `articles`.`id`) FROM `articles` INNER JOIN `users` `authors` ON `authors`.`id` = `articles`.`user_id`
--;
SELECT COUNT(*) FROM (SELECT 1 AS one FROM `articles` LIMIT 10 OFFSET 2) subquery_for_count
--;
INSERT INTO `articles` (`title`, `created_at`) VALUES ('It''s \"x\"', '2026-12-26 10:00:00.123456')
--;
INSERT INTO `articles` (`title`) VALUES ('a') ON DUPLICATE KEY UPDATE `title`=`title`
--;
INSERT INTO `articles` (`title`) VALUES ('a') AS `articles_values` ON DUPLICATE KEY UPDATE `updated_at`=(CASE WHEN (`articles`.`title`<=>`articles_values`.`title`) THEN `articles`.`updated_at` ELSE CURRENT_TIMESTAMP(6) END),`title`=`articles_values`.`title`
--;
UPDATE `articles` SET `articles`.`views` = COALESCE(`articles`.`views`, 0) + 1 WHERE `articles`.`id` = 1
--;
UPDATE `articles` SET `a` = 1 WHERE (`articles`.`id`) IN (SELECT `id` FROM (SELECT DISTINCT `articles`.`id` FROM `articles` LIMIT 1) AS __active_record_temp)
--;
DELETE FROM `articles` WHERE `articles`.`id` IN (1, 2, NULL)
--;
SELECT fk.referenced_table_name AS 'to_table', fk.referenced_column_name AS 'primary_key', fk.column_name AS 'column', fk.constraint_name AS 'name', fk.ordinal_position AS 'position', rc.update_rule AS 'on_update', rc.delete_rule AS 'on_delete' FROM information_schema.referential_constraints rc JOIN information_schema.key_column_usage fk USING (constraint_schema, constraint_name) WHERE fk.referenced_column_name IS NOT NULL AND fk.table_schema = database() AND fk.table_name = 'a'
--;
SELECT statistics.index_name FROM information_schema.statistics WHERE NOT statistics.non_unique AND statistics.column_name = 'id'
--;
SHOW KEYS FROM `articles`
--;
SHOW FULL FIELDS FROM `articles`
--;
SHOW CREATE TABLE `articles`
--;
SELECT GET_LOCK('3029450134', 0)
--;
SELECT RELEASE_LOCK('3029450134')
--;
BEGIN
--;
COMMIT
--;
SELECT @@max_allowed_packet
--;
SELECT `a`.* FROM `a` WHERE `a`.`x` = x'414243' AND `a`.`y` = 0xff AND `a`.`t` >= '2020-01-01' AND `a`.`t` < '2020-02-01' ORDER BY FIELD(`a`.`id`, 3, 1, 2), `a`.`created_at` ASC FOR UPDATE NOWAIT
--;
EXPLAIN ANALYZE SELECT 1
--;
EXPLAIN FORMAT=JSON SELECT 1 FROM `a`
--;
WITH RECURSIVE `tree` AS ((SELECT `id` FROM `a` WHERE `parent_id` IS NULL) UNION ALL (SELECT `a`.`id` FROM `a` INNER JOIN `tree` ON `a`.`parent_id` = `tree`.`id`)) SELECT * FROM `tree`
