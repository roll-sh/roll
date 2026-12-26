CREATE DATABASE `prisma`;
s1: USE `prisma`;
-- volatile: @@socket
s1: SELECT @@socket, @@max_allowed_packet, @@wait_timeout;
s2: USE `prisma`;
-- volatile: @@socket
s2: SELECT @@socket, @@max_allowed_packet, @@wait_timeout;
s1 leaves;
s2: SELECT @@version, @@GLOBAL.version;
s2: SELECT @@lower_case_table_names;
s2 leaves;
s3: USE `prisma`;
s4: USE `prisma`;
s3 leaves;
s4: SELECT @@version, @@GLOBAL.version;
s4: SELECT @@lower_case_table_names;
s4: SELECT TABLE_NAME AS view_name, VIEW_DEFINITION AS view_sql
FROM INFORMATION_SCHEMA.VIEWS
WHERE TABLE_SCHEMA = 'prisma';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT DISTINCT
              BINARY table_info.table_name AS table_name,
              table_info.create_options AS create_options,
              table_info.table_comment AS table_comment
            FROM information_schema.tables AS table_info
            JOIN information_schema.columns AS column_info
                ON BINARY column_info.table_name = BINARY table_info.table_name
            WHERE
                table_info.table_schema = 'prisma'
                AND column_info.table_schema = 'prisma'
                -- Exclude views.
                AND table_info.table_type = 'BASE TABLE'
            ORDER BY BINARY table_info.table_name;
s4: SELECT
	tc.table_schema AS namespace,
	tc.table_name AS table_name,
	tc.constraint_name AS constraint_name,
	LOWER(tc.constraint_type) AS constraint_type,
	cc.check_clause AS constraint_definition
FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
LEFT JOIN INFORMATION_SCHEMA.CHECK_CONSTRAINTS cc
	ON cc.constraint_schema = tc.table_schema
	AND cc.constraint_name = tc.constraint_name
WHERE constraint_type = 'CHECK'
ORDER BY namespace, table_name, constraint_type, constraint_name;
s4: SELECT
                column_name column_name,
                data_type data_type,
                column_type full_data_type,
                character_maximum_length character_maximum_length,
                numeric_precision numeric_precision,
                numeric_scale numeric_scale,
                datetime_precision datetime_precision,
                column_default column_default,
                is_nullable is_nullable,
                extra extra,
                table_name table_name,
                IF(column_comment = '', NULL, column_comment) AS column_comment
            FROM information_schema.columns
            WHERE table_schema = 'prisma'
            ORDER BY ordinal_position;
s4: SELECT
                kcu.constraint_name constraint_name,
                kcu.column_name column_name,
                kcu.referenced_table_name referenced_table_name,
                kcu.referenced_column_name referenced_column_name,
                kcu.ordinal_position ordinal_position,
                kcu.table_name table_name,
                rc.delete_rule delete_rule,
                rc.update_rule update_rule
            FROM information_schema.key_column_usage AS kcu
            INNER JOIN information_schema.referential_constraints AS rc ON
                BINARY kcu.constraint_name = BINARY rc.constraint_name
            WHERE
                BINARY kcu.table_schema = 'prisma'
                AND BINARY rc.constraint_schema = 'prisma'
                AND kcu.referenced_column_name IS NOT NULL

            ORDER BY
                BINARY kcu.table_schema,
                BINARY kcu.table_name,
                BINARY kcu.constraint_name,
                kcu.ordinal_position;
s4: SELECT
    table_name AS table_name,
    index_name AS index_name,
    column_name AS column_name,
    sub_part AS partial,
    seq_in_index AS seq_in_index,
    collation AS column_order,
    non_unique AS non_unique,
    index_type AS index_type
FROM information_schema.statistics
WHERE table_schema = 'prisma'
ORDER BY BINARY table_name, BINARY index_name, seq_in_index;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s4: SELECT routine_name AS name,
                routine_definition AS definition
            FROM information_schema.routines
            WHERE ROUTINE_SCHEMA = 'prisma'
            AND ROUTINE_TYPE = 'PROCEDURE';
s4: CREATE TABLE `User` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `email` VARCHAR(191) NOT NULL,
    `name` VARCHAR(100) NULL,
    `role` ENUM('USER', 'ADMIN') NOT NULL DEFAULT 'USER',
    `score` DOUBLE NOT NULL DEFAULT 0,
    `balance` DECIMAL(12, 2) NOT NULL DEFAULT 0,
    `big` BIGINT NOT NULL DEFAULT 0,
    `bin` LONGBLOB NULL,
    `meta` JSON NULL,
    `createdAt` DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
    `updatedAt` DATETIME(3) NOT NULL,

    UNIQUE INDEX `User_email_key`(`email`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s4: CREATE TABLE `Post` (
    `id` VARCHAR(191) NOT NULL,
    `title` VARCHAR(191) NOT NULL,
    `body` TEXT NULL,
    `published` BOOLEAN NOT NULL DEFAULT false,
    `authorId` INTEGER NOT NULL,

    INDEX `Post_authorId_published_idx`(`authorId`, `published`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s4: CREATE TABLE `Tag` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `name` VARCHAR(191) NOT NULL,

    UNIQUE INDEX `Tag_name_key`(`name`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s4: CREATE TABLE `_PostToTag` (
    `A` VARCHAR(191) NOT NULL,
    `B` INTEGER NOT NULL,

    UNIQUE INDEX `_PostToTag_AB_unique`(`A`, `B`),
    INDEX `_PostToTag_B_index`(`B`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s4: ALTER TABLE `Post` ADD CONSTRAINT `Post_authorId_fkey` FOREIGN KEY (`authorId`) REFERENCES `User`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s4: ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_A_fkey` FOREIGN KEY (`A`) REFERENCES `Post`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s4: ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_B_fkey` FOREIGN KEY (`B`) REFERENCES `Tag`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s4 leaves;
s5: USE `prisma`;
s6: USE `prisma`;
s6 leaves;
s5 leaves;
s7: USE `prisma`;
s8: USE `prisma`;
s7 leaves;
s8: SELECT GET_LOCK('prisma_migrate', 10);
s8: CREATE TABLE _prisma_migrations (
    id                      VARCHAR(36) PRIMARY KEY NOT NULL,
    checksum                VARCHAR(64) NOT NULL,
    finished_at             DATETIME(3),
    migration_name          VARCHAR(255) NOT NULL,
    logs                    TEXT,
    rolled_back_at          DATETIME(3),
    started_at              DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
    applied_steps_count     INTEGER UNSIGNED NOT NULL DEFAULT 0
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s8: INSERT INTO `_prisma_migrations` (`id`,`checksum`,`logs`,`started_at`,`finished_at`,`migration_name`) VALUES ('03284f76-e16a-42fb-b85b-759e50c6b247','bebbff4b994614eed02508fe8bc684f6d0a666c53fc84ef14e905d0f42d93691','','2026-12-26 08:42:45.504462','2026-12-26 08:42:45.504462','1_init');
s8 leaves;
s9: USE `prisma`;
s10: USE `prisma`;
s10 leaves;
s9 leaves;
s11: USE `prisma`;
s12: USE `prisma`;
s11 leaves;
s12: SELECT `id`, `checksum`, `finished_at`, `migration_name`, `logs`, `rolled_back_at`, `started_at`, `applied_steps_count` FROM `_prisma_migrations` ORDER BY `started_at` ASC;
s12: CREATE DATABASE `prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59`;
s13: USE `prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59`;
s14: USE `prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59`;
s13 leaves;
s14: -- CreateTable
CREATE TABLE `Post` (
    `id` VARCHAR(191) NOT NULL,
    `title` VARCHAR(191) NOT NULL,
    `body` TEXT NULL,
    `published` BOOLEAN NOT NULL DEFAULT false,
    `authorId` INTEGER NOT NULL,

    INDEX `Post_authorId_published_idx`(`authorId`, `published`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s14: -- CreateTable
CREATE TABLE `Tag` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `name` VARCHAR(191) NOT NULL,

    UNIQUE INDEX `Tag_name_key`(`name`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s14: -- CreateTable
CREATE TABLE `_PostToTag` (
    `A` VARCHAR(191) NOT NULL,
    `B` INTEGER NOT NULL,

    UNIQUE INDEX `_PostToTag_AB_unique`(`A`, `B`),
    INDEX `_PostToTag_B_index`(`B`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s14: -- AddForeignKey
ALTER TABLE `Post` ADD CONSTRAINT `Post_authorId_fkey` FOREIGN KEY (`authorId`) REFERENCES `User`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s14: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_A_fkey` FOREIGN KEY (`A`) REFERENCES `Post`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s14: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_B_fkey` FOREIGN KEY (`B`) REFERENCES `Tag`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s14: SELECT TABLE_NAME AS view_name, VIEW_DEFINITION AS view_sql
FROM INFORMATION_SCHEMA.VIEWS
WHERE TABLE_SCHEMA = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59';
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s14: SELECT DISTINCT
              BINARY table_info.table_name AS table_name,
              table_info.create_options AS create_options,
              table_info.table_comment AS table_comment
            FROM information_schema.tables AS table_info
            JOIN information_schema.columns AS column_info
                ON BINARY column_info.table_name = BINARY table_info.table_name
            WHERE
                table_info.table_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
                AND column_info.table_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
                -- Exclude views.
                AND table_info.table_type = 'BASE TABLE'
            ORDER BY BINARY table_info.table_name;
s14: SELECT
	tc.table_schema AS namespace,
	tc.table_name AS table_name,
	tc.constraint_name AS constraint_name,
	LOWER(tc.constraint_type) AS constraint_type,
	cc.check_clause AS constraint_definition
FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc
LEFT JOIN INFORMATION_SCHEMA.CHECK_CONSTRAINTS cc
	ON cc.constraint_schema = tc.table_schema
	AND cc.constraint_name = tc.constraint_name
WHERE constraint_type = 'CHECK'
ORDER BY namespace, table_name, constraint_type, constraint_name;
s14: SELECT
                column_name column_name,
                data_type data_type,
                column_type full_data_type,
                character_maximum_length character_maximum_length,
                numeric_precision numeric_precision,
                numeric_scale numeric_scale,
                datetime_precision datetime_precision,
                column_default column_default,
                is_nullable is_nullable,
                extra extra,
                table_name table_name,
                IF(column_comment = '', NULL, column_comment) AS column_comment
            FROM information_schema.columns
            WHERE table_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
            ORDER BY ordinal_position;
s14: SELECT
                kcu.constraint_name constraint_name,
                kcu.column_name column_name,
                kcu.referenced_table_name referenced_table_name,
                kcu.referenced_column_name referenced_column_name,
                kcu.ordinal_position ordinal_position,
                kcu.table_name table_name,
                rc.delete_rule delete_rule,
                rc.update_rule update_rule
            FROM information_schema.key_column_usage AS kcu
            INNER JOIN information_schema.referential_constraints AS rc ON
                BINARY kcu.constraint_name = BINARY rc.constraint_name
            WHERE
                BINARY kcu.table_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
                AND BINARY rc.constraint_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
                AND kcu.referenced_column_name IS NOT NULL

            ORDER BY
                BINARY kcu.table_schema,
                BINARY kcu.table_name,
                BINARY kcu.constraint_name,
                kcu.ordinal_position;
s14: SELECT
    table_name AS table_name,
    index_name AS index_name,
    column_name AS column_name,
    sub_part AS partial,
    seq_in_index AS seq_in_index,
    collation AS column_order,
    non_unique AS non_unique,
    index_type AS index_type
FROM information_schema.statistics
WHERE table_schema = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
ORDER BY BINARY table_name, BINARY index_name, seq_in_index;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s14: SELECT routine_name AS name,
                routine_definition AS definition
            FROM information_schema.routines
            WHERE ROUTINE_SCHEMA = 'prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59'
            AND ROUTINE_TYPE = 'PROCEDURE';
s14 leaves;
s12: DROP DATABASE IF EXISTS `prisma_migrate_shadow_db_848e5232-1afa-49c8-ae81-296af64d8d59`;
s12: CREATE DATABASE `prisma_migrate_shadow_db_c2e2b28f-129e-445a-9ce0-dc14fa664121`;
s15: USE `prisma_migrate_shadow_db_c2e2b28f-129e-445a-9ce0-dc14fa664121`;
s16: USE `prisma_migrate_shadow_db_c2e2b28f-129e-445a-9ce0-dc14fa664121`;
s15 leaves;
s16: -- CreateTable
CREATE TABLE `Post` (
    `id` VARCHAR(191) NOT NULL,
    `title` VARCHAR(191) NOT NULL,
    `body` TEXT NULL,
    `published` BOOLEAN NOT NULL DEFAULT false,
    `authorId` INTEGER NOT NULL,

    INDEX `Post_authorId_published_idx`(`authorId`, `published`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s16: -- CreateTable
CREATE TABLE `Tag` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `name` VARCHAR(191) NOT NULL,

    UNIQUE INDEX `Tag_name_key`(`name`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s16: -- CreateTable
CREATE TABLE `_PostToTag` (
    `A` VARCHAR(191) NOT NULL,
    `B` INTEGER NOT NULL,

    UNIQUE INDEX `_PostToTag_AB_unique`(`A`, `B`),
    INDEX `_PostToTag_B_index`(`B`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s16: -- AddForeignKey
ALTER TABLE `Post` ADD CONSTRAINT `Post_authorId_fkey` FOREIGN KEY (`authorId`) REFERENCES `User`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s16: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_A_fkey` FOREIGN KEY (`A`) REFERENCES `Post`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s16: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_B_fkey` FOREIGN KEY (`B`) REFERENCES `Tag`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s16 leaves;
s12: DROP DATABASE IF EXISTS `prisma_migrate_shadow_db_c2e2b28f-129e-445a-9ce0-dc14fa664121`;
s12: SELECT GET_LOCK('prisma_migrate', 10);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s12: SELECT DISTINCT BINARY table_info.table_name AS table_name
                FROM information_schema.tables AS table_info
                JOIN information_schema.columns AS column_info
                    ON BINARY column_info.table_name = BINARY table_info.table_name
                WHERE
                    table_info.table_schema = 'prisma'
                    AND column_info.table_schema = 'prisma'
                    -- Exclude views.
                    AND table_info.table_type = 'BASE TABLE'
                ORDER BY BINARY table_info.table_name;
s12: SELECT `id`, `checksum`, `finished_at`, `migration_name`, `logs`, `rolled_back_at`, `started_at`, `applied_steps_count` FROM `_prisma_migrations` ORDER BY `started_at` ASC;
s12: SELECT GET_LOCK('prisma_migrate', 10);
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s12: SELECT DISTINCT BINARY table_info.table_name AS table_name
                FROM information_schema.tables AS table_info
                JOIN information_schema.columns AS column_info
                    ON BINARY column_info.table_name = BINARY table_info.table_name
                WHERE
                    table_info.table_schema = 'prisma'
                    AND column_info.table_schema = 'prisma'
                    -- Exclude views.
                    AND table_info.table_type = 'BASE TABLE'
                ORDER BY BINARY table_info.table_name;
s12: INSERT INTO `_prisma_migrations` (`id`,`checksum`,`started_at`,`migration_name`) VALUES ('67344149-001e-4ada-b96c-5ad6e509bf81','cb904c68d651c262ae06c60e1047976a6792eb13af74d75f3467223b8add6c3b','2026-12-26 08:42:57.669088','20261226084257_second');
s12: -- AlterTable
ALTER TABLE `User` ADD COLUMN `nick` VARCHAR(191) NOT NULL DEFAULT 'n',
    MODIFY `name` VARCHAR(120) NULL;
s12: UPDATE `_prisma_migrations` SET `applied_steps_count` = (`applied_steps_count` + 1) WHERE `id` = '67344149-001e-4ada-b96c-5ad6e509bf81';
s12: UPDATE `_prisma_migrations` SET `finished_at` = '2026-12-26 08:42:57.723551' WHERE `id` = '67344149-001e-4ada-b96c-5ad6e509bf81';
s12 leaves;
s17: USE `prisma`;
s18: USE `prisma`;
s18 leaves;
s17 leaves;
s19: USE `prisma`;
s20: USE `prisma`;
s20 leaves;
s19 leaves;
s21: USE `prisma`;
s22: USE `prisma`;
s22 leaves;
s21 leaves;
s23: USE `prisma`;
s24: USE `prisma`;
s24 leaves;
s23 leaves;
s25: USE `prisma`;
s26: USE `prisma`;
s25 leaves;
s26: DROP DATABASE `prisma`;
s26: CREATE DATABASE `prisma`;
s26: USE `prisma`;
s26: SELECT GET_LOCK('prisma_migrate', 10);
s26: CREATE TABLE _prisma_migrations (
    id                      VARCHAR(36) PRIMARY KEY NOT NULL,
    checksum                VARCHAR(64) NOT NULL,
    finished_at             DATETIME(3),
    migration_name          VARCHAR(255) NOT NULL,
    logs                    TEXT,
    rolled_back_at          DATETIME(3),
    started_at              DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
    applied_steps_count     INTEGER UNSIGNED NOT NULL DEFAULT 0
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s26: INSERT INTO `_prisma_migrations` (`id`,`checksum`,`started_at`,`migration_name`) VALUES ('f5501a92-5133-46d4-b6b4-2d4b9936ff0a','bebbff4b994614eed02508fe8bc684f6d0a666c53fc84ef14e905d0f42d93691','2026-12-26 08:43:33.044031','1_init');
s26: -- CreateTable
CREATE TABLE `Post` (
    `id` VARCHAR(191) NOT NULL,
    `title` VARCHAR(191) NOT NULL,
    `body` TEXT NULL,
    `published` BOOLEAN NOT NULL DEFAULT false,
    `authorId` INTEGER NOT NULL,

    INDEX `Post_authorId_published_idx`(`authorId`, `published`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s26: -- CreateTable
CREATE TABLE `Tag` (
    `id` INTEGER NOT NULL AUTO_INCREMENT,
    `name` VARCHAR(191) NOT NULL,

    UNIQUE INDEX `Tag_name_key`(`name`),
    PRIMARY KEY (`id`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s26: -- CreateTable
CREATE TABLE `_PostToTag` (
    `A` VARCHAR(191) NOT NULL,
    `B` INTEGER NOT NULL,

    UNIQUE INDEX `_PostToTag_AB_unique`(`A`, `B`),
    INDEX `_PostToTag_B_index`(`B`)
) DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
s26: -- AddForeignKey
ALTER TABLE `Post` ADD CONSTRAINT `Post_authorId_fkey` FOREIGN KEY (`authorId`) REFERENCES `User`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s26: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_A_fkey` FOREIGN KEY (`A`) REFERENCES `Post`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s26: -- AddForeignKey
ALTER TABLE `_PostToTag` ADD CONSTRAINT `_PostToTag_B_fkey` FOREIGN KEY (`B`) REFERENCES `Tag`(`id`) ON DELETE CASCADE ON UPDATE CASCADE;
s26: UPDATE `_prisma_migrations` SET `applied_steps_count` = (`applied_steps_count` + 1) WHERE `id` = 'f5501a92-5133-46d4-b6b4-2d4b9936ff0a';
s26: UPDATE `_prisma_migrations` SET `finished_at` = '2026-12-26 08:43:33.174543' WHERE `id` = 'f5501a92-5133-46d4-b6b4-2d4b9936ff0a';
s26: INSERT INTO `_prisma_migrations` (`id`,`checksum`,`started_at`,`migration_name`) VALUES ('dd16a287-cd27-4789-8db4-0d61f418e39a','cb904c68d651c262ae06c60e1047976a6792eb13af74d75f3467223b8add6c3b','2026-12-26 08:43:33.178454','20261226084257_second');
s26: -- AlterTable
ALTER TABLE `User` ADD COLUMN `nick` VARCHAR(191) NOT NULL DEFAULT 'n',
    MODIFY `name` VARCHAR(120) NULL;
s26: UPDATE `_prisma_migrations` SET `applied_steps_count` = (`applied_steps_count` + 1) WHERE `id` = 'dd16a287-cd27-4789-8db4-0d61f418e39a';
s26: UPDATE `_prisma_migrations` SET `finished_at` = '2026-12-26 08:43:33.197463' WHERE `id` = 'dd16a287-cd27-4789-8db4-0d61f418e39a';
s26 leaves;
s27: USE `prisma`;
s28: USE `prisma`;
s28 leaves;
s27 leaves;
s29: USE `prisma`;
s30: USE `prisma`;
s29 leaves;
s30: SELECT GET_LOCK('prisma_migrate', 10);
s30 leaves;
s31: USE `prisma`;
s32: USE `prisma`;
s31 leaves;
s32: BEGIN;
s32: INSERT INTO `prisma`.`User` (`id`,`email`,`name`,`nick`,`role`,`score`,`balance`,`big`,`bin`,`meta`,`createdAt`,`updatedAt`) VALUES (NULL,'a@x.io','A','n','USER','0','0',0,'\0?','{\"a\":[1]}','2026-12-26 08:43:37.148000','2026-12-26 08:43:37.148000');
s32: INSERT INTO `prisma`.`Post` (`id`,`title`,`published`,`authorId`) VALUES ('p1','t1',0,1);
s32: INSERT INTO `prisma`.`Tag` (`id`,`name`) VALUES (NULL,'x');
s32: INSERT IGNORE INTO `prisma`.`_PostToTag` (`A`,`B`) VALUES ('p1',1);
s32: INSERT INTO `prisma`.`Tag` (`id`,`name`) VALUES (NULL,'y');
s32: INSERT IGNORE INTO `prisma`.`_PostToTag` (`A`,`B`) VALUES ('p1',2);
s32: INSERT INTO `prisma`.`Post` (`id`,`title`,`published`,`authorId`) VALUES ('p2','t2',1,1);
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE `prisma`.`User`.`id` = 1 LIMIT 1 OFFSET 0;
s32: COMMIT;
s32: BEGIN;
s32: INSERT IGNORE INTO `prisma`.`User` (`email`,`nick`,`role`,`score`,`balance`,`big`,`createdAt`,`updatedAt`) VALUES ('b@x.io','n','USER','0','0',0,'2026-12-26 08:43:37.159000','2026-12-26 08:43:37.159000'), ('c@x.io','n','ADMIN','1.5','12.34',0,'2026-12-26 08:43:37.159000','2026-12-26 08:43:37.159000');
s32: COMMIT;
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt`, COALESCE(`aggr_selection_0_Post`.`_aggr_count_posts`, 0) AS `_aggr_count_posts` FROM `prisma`.`User` LEFT JOIN (SELECT `prisma`.`Post`.`authorId`, COUNT(*) AS `_aggr_count_posts` FROM `prisma`.`Post` WHERE 1=1 GROUP BY `prisma`.`Post`.`authorId`) AS `aggr_selection_0_Post` ON (`prisma`.`User`.`id` = `aggr_selection_0_Post`.`authorId`) WHERE (`prisma`.`User`.`email` LIKE '%x.io%' AND (`prisma`.`User`.`role` = 'ADMIN' OR EXISTS(SELECT `t0`.`authorId` FROM `prisma`.`Post` AS `t0` WHERE (`t0`.`published` = 1 AND (`prisma`.`User`.`id`) = (`t0`.`authorId`) AND `t0`.`authorId` IS NOT NULL)))) ORDER BY `prisma`.`User`.`id` ASC LIMIT 5 OFFSET 0;
s32: SELECT `prisma`.`Post`.`id`, `prisma`.`Post`.`title`, `prisma`.`Post`.`body`, `prisma`.`Post`.`published`, `prisma`.`Post`.`authorId` FROM `prisma`.`Post` WHERE `prisma`.`Post`.`authorId` IN (1,3) ORDER BY `prisma`.`Post`.`title` DESC;
s32: SELECT `prisma`.`_PostToTag`.`A`, `prisma`.`_PostToTag`.`B` FROM `prisma`.`_PostToTag` WHERE `prisma`.`_PostToTag`.`A` IN ('p2','p1');
s32: SELECT `prisma`.`Tag`.`id`, `prisma`.`Tag`.`name` FROM `prisma`.`Tag` WHERE `prisma`.`Tag`.`id` IN (1,2);
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE (`prisma`.`User`.`email` = 'a@x.io' AND 1=1) LIMIT 1 OFFSET 0;
s32: BEGIN;
s32: SELECT `prisma`.`User`.`id` FROM `prisma`.`User` WHERE (`prisma`.`User`.`email` = 'b@x.io' AND 1=1);
s32: UPDATE `prisma`.`User` SET `name` = 'B', `updatedAt` = '2026-12-26 08:43:37.173000' WHERE (`prisma`.`User`.`id` IN (2) AND (`prisma`.`User`.`email` = 'b@x.io' AND 1=1));
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE `prisma`.`User`.`id` = 2 LIMIT 1 OFFSET 0;
s32: COMMIT;
s32: BEGIN;
s32: SELECT `prisma`.`User`.`id` FROM `prisma`.`User` WHERE (`prisma`.`User`.`id` = 1 AND 1=1) LIMIT 1 OFFSET 0;
s32: UPDATE `prisma`.`User` SET `score` = (`prisma`.`User`.`score` + '2'), `updatedAt` = '2026-12-26 08:43:37.177000' WHERE (`prisma`.`User`.`id` IN (1) AND (`prisma`.`User`.`id` = 1 AND 1=1));
s32: SELECT `prisma`.`Post`.`id`, `prisma`.`Post`.`authorId` FROM `prisma`.`Post` WHERE (1=1 AND `prisma`.`Post`.`authorId` IN (1));
s32: UPDATE `prisma`.`Post` SET `published` = 1 WHERE (`prisma`.`Post`.`id` IN ('p1','p2') AND 1=1);
s32: COMMIT;
s32: SELECT AVG(`score`) AS `_avg$score`, SUM(`balance`) AS `_sum$balance`, COUNT(*) AS `_count$_all`, MAX(`createdAt`) AS `_max$createdAt` FROM (SELECT `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`id`, `prisma`.`User`.`createdAt` FROM `prisma`.`User` WHERE 1=1) AS `sub`;
s32: SELECT COUNT(*) AS `_count$_all`, `prisma`.`User`.`role` FROM `prisma`.`User` WHERE 1=1 GROUP BY `prisma`.`User`.`role` HAVING AVG(`prisma`.`User`.`score`) >= '0' ORDER BY `prisma`.`User`.`role` ASC;
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE (JSON_CONTAINS(JSON_EXTRACT(`prisma`.`User`.`meta`, '$.a[0]'), '1') AND JSON_CONTAINS('1', JSON_EXTRACT(`prisma`.`User`.`meta`, '$.a[0]')));
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE `prisma`.`User`.`id` >= (SELECT `prisma`.`User`.`id` FROM `prisma`.`User` WHERE (`prisma`.`User`.`id`) = (1)) ORDER BY `prisma`.`User`.`id` ASC LIMIT 2 OFFSET 1;
s32: SELECT COUNT(*) AS `_count$_all` FROM (SELECT `prisma`.`Post`.`id` FROM `prisma`.`Post` LEFT JOIN `prisma`.`User` AS `j0` ON (`j0`.`id`) = (`prisma`.`Post`.`authorId`) WHERE (`j0`.`role` = 'USER' AND (`j0`.`id` IS NOT NULL))) AS `sub`;
s32: BEGIN;
s32: SELECT `prisma`.`Post`.`id`, `prisma`.`Post`.`title`, `prisma`.`Post`.`body`, `prisma`.`Post`.`published`, `prisma`.`Post`.`authorId` FROM `prisma`.`Post` WHERE (`prisma`.`Post`.`id` = 'p2' AND 1=1) LIMIT 1 OFFSET 0;
s32: DELETE FROM `prisma`.`Post` WHERE (`prisma`.`Post`.`id` = 'p2' AND 1=1);
s32: DELETE FROM `prisma`.`Tag` WHERE NOT EXISTS(SELECT `t0`.`B` FROM `prisma`.`_PostToTag` AS `t0` INNER JOIN `prisma`.`Post` AS `j0` ON (`j0`.`id`) = (`t0`.`A`) WHERE (1=1 AND (`prisma`.`Tag`.`id`) = (`t0`.`B`) AND `t0`.`B` IS NOT NULL));
s32: COMMIT;
s32: SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;
s32: BEGIN;
s32: SELECT * FROM User WHERE id = 1 FOR UPDATE;
s32: SELECT `prisma`.`User`.`id`, `prisma`.`User`.`email`, `prisma`.`User`.`name`, `prisma`.`User`.`nick`, `prisma`.`User`.`role`, `prisma`.`User`.`score`, `prisma`.`User`.`balance`, `prisma`.`User`.`big`, `prisma`.`User`.`bin`, `prisma`.`User`.`meta`, `prisma`.`User`.`createdAt`, `prisma`.`User`.`updatedAt` FROM `prisma`.`User` WHERE (`prisma`.`User`.`id` = 1 AND 1=1) LIMIT 1 OFFSET 0;
s32: DELETE FROM `prisma`.`User` WHERE (`prisma`.`User`.`id` = 1 AND 1=1);
s32: COMMIT;
s32: BEGIN;
s32: INSERT INTO `prisma`.`User` (`id`,`email`,`nick`,`role`,`score`,`balance`,`big`,`createdAt`,`updatedAt`) VALUES (NULL,'b@x.io','n','USER','0','0',0,'2026-12-26 08:43:37.210000','2026-12-26 08:43:37.210000');
s32: ROLLBACK;
s32 leaves;
