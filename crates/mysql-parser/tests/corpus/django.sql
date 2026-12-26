SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED
--;
SET SQL_AUTO_IS_NULL = 0
--;
SELECT VERSION(),
                       @@sql_mode,
                       @@default_storage_engine,
                       @@sql_auto_is_null,
                       @@lower_case_table_names,
                       CONVERT_TZ('2001-01-01 01:00:00', 'UTC', 'UTC') IS NOT NULL
--;
SHOW FULL TABLES
--;
CREATE TABLE `auth_permission` (`id` integer AUTO_INCREMENT NOT NULL PRIMARY KEY, `name` varchar(50) NOT NULL, `content_type_id` integer NOT NULL, `u` integer UNSIGNED NOT NULL CHECK (`u` >= 0), `b` bool NOT NULL, `d` double precision NULL, `j` json NOT NULL, `uuid` char(32) NOT NULL, `lt` longtext NOT NULL, `dt` datetime(6) NOT NULL)
--;
ALTER TABLE `auth_permission` ADD CONSTRAINT `auth_permission_content_type_id_codename_01ab375a_uniq` UNIQUE (`content_type_id`, `codename`)
--;
ALTER TABLE `t` ADD COLUMN `x` varchar(10) DEFAULT 'a' NOT NULL
--;
ALTER TABLE `t` ALTER COLUMN `x` DROP DEFAULT
--;
ALTER TABLE `t` ADD COLUMN `x_id` bigint NULL , ADD CONSTRAINT `x_fk` FOREIGN KEY (`x_id`) REFERENCES `y`(`id`)
--;
CREATE INDEX `django_session_expire_date_a5c62663` ON `django_session` (`expire_date`)
--;
SELECT `auth_user`.`id`, `auth_user`.`password` FROM `auth_user` WHERE `auth_user`.`username` = 'admin' LIMIT 21
--;
SELECT (1) AS `a` FROM `auth_user` WHERE `auth_user`.`username` LIKE BINARY 'a%' LIMIT 1
--;
SELECT 1 AS `a` FROM `t` WHERE REGEXP_LIKE(`t`.`name`, '^a', 'c')
--;
SELECT COUNT(*) AS `__count` FROM `t` WHERE NOT (`t`.`a` = 1 AND `t`.`a` IS NOT NULL)
--;
SELECT CAST(DATE_FORMAT(`t`.`d`, '%Y-%m-01') AS DATE) AS `m`, EXTRACT(YEAR FROM `t`.`d`) AS `y`, DAYOFWEEK(CONVERT_TZ(`t`.`d`, 'UTC', 'Europe/Paris')) FROM `t` GROUP BY 1 ORDER BY NULL
--;
SELECT TIMESTAMPDIFF(MICROSECOND, `t`.`a`, `t`.`b`) AS `x`, (`t`.`a` + INTERVAL 86400000000 MICROSECOND) AS `y` FROM `t`
--;
INSERT INTO `django_migrations` (`app`, `name`, `applied`) VALUES ('a', 'b', '2026-12-26 10:00:00.000000')
--;
UPDATE `t` SET `x` = CASE WHEN (`t`.`id` = 1) THEN 'a' WHEN (`t`.`id` = 2) THEN 'b' ELSE NULL END WHERE `t`.`id` IN (1, 2)
--;
DELETE FROM `django_session` WHERE `django_session`.`session_key` IN ('x')
--;
SELECT `t`.`id` FROM `t` WHERE EXISTS(SELECT 1 AS `a` FROM `u` U0 WHERE U0.`t_id` = (`t`.`id`) LIMIT 1)
--;
SELECT `t`.`id`, SUM(`t`.`a`) OVER (PARTITION BY `t`.`b` ORDER BY `t`.`c` ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS `s` FROM `t`
--;
SELECT JSON_EXTRACT(`t`.`j`, '$."a"') = JSON_EXTRACT('1', '$') FROM `t` WHERE JSON_TYPE(JSON_EXTRACT(`t`.`j`, '$."b"')) = 'NULL' AND JSON_CONTAINS_PATH(`t`.`j`, 'one', '$."c"')
--;
            SELECT kc.`constraint_name`, kc.`column_name`,
                kc.`referenced_table_name`, kc.`referenced_column_name`
            FROM information_schema.key_column_usage AS kc
            WHERE
                kc.table_schema = DATABASE() AND
                (kc.table_name = 'x')
            ORDER BY kc.`ordinal_position`
--;
SHOW INDEX FROM `t`
--;
SHOW CREATE TABLE `t`
--;
SELECT `t`.`id` FROM `t` ORDER BY `t`.`name` COLLATE `utf8mb4_bin` ASC, `t`.`a` IS NULL, `t`.`a` DESC
--;
(SELECT `t`.`id` AS `col1` FROM `t` WHERE `t`.`a` = 1) UNION (SELECT `t`.`id` AS `col1` FROM `t` WHERE `t`.`a` = 2) ORDER BY (1) ASC
--;
SAVEPOINT `s140_x1`
--;
RELEASE SAVEPOINT `s140_x1`
--;
ROLLBACK TO SAVEPOINT `s140_x1`
--;
SELECT ST_AsText(`t`.`g`), ST_Distance_Sphere(`t`.`g`, ST_GeomFromText('POINT(1 1)', 4326)) FROM `t` WHERE MBRContains(ST_GeomFromText('POINT(1 1)', 0), `t`.`g`)
--;
SET FOREIGN_KEY_CHECKS = 0; 
