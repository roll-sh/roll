SET NAMES utf8mb4 COLLATE utf8mb4_unicode_ci
--;
-- CreateTable
CREATE TABLE `User` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `email` VARCHAR(191) NOT NULL,
    `role` ENUM('USER', 'ADMIN') NOT NULL DEFAULT 'USER',
    `createdAt` DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
    `data` JSON NULL,
    `price` DECIMAL(65, 30) NOT NULL,
    `big` BIGINT UNSIGNED NOT NULL,
    `bytes` LONGBLOB NULL,
    `flag` BOOLEAN NOT NULL DEFAULT false,

    UNIQUE INDEX `User_email_key`(`email`),
    INDEX `a_idx`(`createdAt` DESC, `email`(10)),
    FULLTEXT INDEX `ft`(`email`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
--;
-- AddForeignKey
ALTER TABLE `Post` ADD CONSTRAINT `Post_authorId_fkey` FOREIGN KEY (`authorId`) REFERENCES `User`(`id`) ON DELETE SET NULL ON UPDATE CASCADE;
--;
ALTER TABLE `User` DROP COLUMN `a`,
    ADD COLUMN `b` VARCHAR(191) NOT NULL,
    MODIFY `c` INTEGER NULL;
--;
SELECT `main`.`User`.`id`, `main`.`User`.`email` FROM `main`.`User` WHERE (`main`.`User`.`email` = ? AND 1=1) LIMIT ? OFFSET ? /* traceparent=00-00-00-00 */
--;
SELECT `t1`.`id`, `t2`.`_aggr_count` FROM `User` AS `t1` LEFT JOIN (SELECT `authorId`, COUNT(*) AS `_aggr_count` FROM `Post` WHERE 1=1 GROUP BY `authorId`) AS `t2` ON (`t1`.`id` = `t2`.`authorId`) WHERE 1=1 ORDER BY `t2`.`_aggr_count` DESC
--;
SELECT JSON_OBJECT('id', `t1`.`id`, 'posts', (SELECT COALESCE(JSON_ARRAYAGG(`__prisma_data__`), CONVERT('[]', JSON)) AS `__prisma_data__` FROM (SELECT `t4`.`__prisma_data__` FROM (SELECT JSON_OBJECT('id', `t3`.`id`) AS `__prisma_data__` FROM (SELECT `t2`.* FROM `Post` AS `t2` WHERE `t1`.`id` = `t2`.`authorId`) AS `t3`) AS `t4`) AS `t5`)) FROM `User` AS `t1`
--;
INSERT INTO `main`.`User` (`id`,`email`) VALUES (?,?), (?,DEFAULT)
--;
UPDATE `main`.`User` SET `views` = (`main`.`User`.`views` + ?) WHERE (`main`.`User`.`id` IN (?) AND (`main`.`User`.`id` = ? AND 1=1))
--;
DELETE FROM `main`.`User` WHERE (`main`.`User`.`id` IN (?,?,?,?) AND (1=1 OR NOT 1=0))
--;
INSERT INTO `User` (`email`) VALUES (?) ON DUPLICATE KEY UPDATE `email` = ?
--;
SELECT `id` FROM `User` WHERE (MATCH (`email`)AGAINST (? IN BOOLEAN MODE))
--;
SELECT BINARY table_info.table_name AS table_name, table_info.table_comment AS table_comment FROM information_schema.tables AS table_info WHERE table_info.table_schema = ? AND table_info.table_type = 'BASE TABLE' ORDER BY BINARY table_info.table_name
--;
SELECT BINARY view_definition AS d FROM information_schema.views WHERE table_schema = ?
--;
SELECT DISTINCT BINARY index_name AS index_name, non_unique, BINARY column_name, sub_part, BINARY collation AS column_order, BINARY index_type FROM INFORMATION_SCHEMA.STATISTICS WHERE table_schema = ? ORDER BY BINARY table_name, seq_in_index
--;
SELECT @@lower_case_table_names, @@GLOBAL.version, @@socket
--;
SELECT GET_LOCK('prisma_migrate', 10)
--;
create table `users` (`id` serial, `name` varchar(255), `at` timestamp default (now()) on update CURRENT_TIMESTAMP, constraint `users_id` primary key(`id`), constraint `c1` check(`users`.`id` > 5))
--;
select `id`, `name`, (select count(*) from `posts`) as `n` from `users` where (`users`.`id` = ? and lower(`users`.`name`) like ?) for update skip locked
--;
WITH `sq` AS (select `id` from `users`), `sq2`(`x`, `y`) AS (select 1, 2) select `id` from `sq` intersect select `x` from `sq2` except all select 3
--;
SELECT `u`.`id`, `u`.`name` AS `u_name` FROM `user` `u` LEFT JOIN `profile` `p` ON `p`.`id`=`u`.`pid` AND (`p`.`deletedAt` IS NULL) WHERE ( (`u`.`a` = ?) ) AND ( `u`.`b` IS NULL ) ORDER BY `u`.`id` DESC LIMIT 10 OFFSET 20
--;
SELECT COUNT(1) AS `cnt` FROM `user` `u`
--;
START TRANSACTION READ ONLY
--;
SET SESSION TRANSACTION READ ONLY
--;
CREATE UNIQUE INDEX `IDX_1` ON `user` (`email`)
--;
SHOW CREATE TABLE `main`.`user`
--;
SELECT * FROM `INFORMATION_SCHEMA`.`COLUMNS` WHERE `TABLE_SCHEMA` = 'x' AND `TABLE_NAME` = 'y' UNION SELECT * FROM `INFORMATION_SCHEMA`.`COLUMNS`
