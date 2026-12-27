/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */
--;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
--;
/*!50503 SET NAMES utf8mb4 */;
--;
/*!40103 SET TIME_ZONE='+00:00' */;
--;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
--;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
--;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
--;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;
--;
SET @MYSQLDUMP_TEMP_LOG_BIN = @@SESSION.SQL_LOG_BIN;
--;
SET @@SESSION.SQL_LOG_BIN= 0;
--;
SET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ '3e11fa47-71ca-11e1-9e33-c80aa9429562:1-5';
--;
--
-- Current Database: `shop`
--

CREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop` /*!40100 DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci */ /*!80016 DEFAULT ENCRYPTION='N' */;
--;
USE `shop`;
--;
/*!40000 DROP DATABASE IF EXISTS `shop`*/;
--;
DROP TABLE IF EXISTS `orders`;
--;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
--;
CREATE TABLE `orders` (
  `id` bigint unsigned NOT NULL AUTO_INCREMENT,
  `code` varchar(32) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  `note` text COLLATE utf8mb4_unicode_ci,
  `total` decimal(12,2) NOT NULL DEFAULT '0.00',
  `net` decimal(12,2) GENERATED ALWAYS AS ((`total` / 1.2)) STORED,
  `upper_code` varchar(32) COLLATE utf8mb4_bin GENERATED ALWAYS AS (upper(`code`)) VIRTUAL COMMENT 'it''s generated',
  `hidden` int DEFAULT NULL /*!80023 INVISIBLE */,
  `created` timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
  `doc` json DEFAULT (json_object()),
  `where` geometry NOT NULL /*!80003 SRID 4326 */,
  `f` float DEFAULT NULL,
  `bits` bit(3) DEFAULT b'101',
  `kind` set('a','b') DEFAULT 'a,b',
  `y` year DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `code` (`code`),
  KEY `note` (`note`(100)),
  KEY `func` ((lower(`note`))),
  KEY `hid` (`total` DESC) /*!80000 INVISIBLE */,
  KEY `mv` ((cast(json_extract(`doc`,_utf8mb4'$.ids') as unsigned array))),
  SPATIAL KEY `geo` (`where`),
  FULLTEXT KEY `ft` (`note`) /*!50100 WITH PARSER `ngram` */ ,
  CONSTRAINT `orders_fk` FOREIGN KEY (`customer`, `region`) REFERENCES `customers` (`id`, `region`) ON DELETE CASCADE ON UPDATE RESTRICT,
  CONSTRAINT `orders_chk_1` CHECK ((`total` >= 0)),
  CONSTRAINT `orders_chk_2` CHECK ((`note` <> _utf8mb4'x')) /*!80016 NOT ENFORCED */
) ENGINE=InnoDB AUTO_INCREMENT=42 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci ROW_FORMAT=DYNAMIC KEY_BLOCK_SIZE=8 STATS_PERSISTENT=1 COMMENT='all \'orders\''
/*!50100 PARTITION BY RANGE (year(`created`))
SUBPARTITION BY HASH (`id`)
SUBPARTITIONS 2
(PARTITION p0 VALUES LESS THAN (2020) ENGINE = InnoDB,
 PARTITION p1 VALUES LESS THAN MAXVALUE ENGINE = InnoDB) */;
--;
LOCK TABLES `orders` WRITE;
--;
/*!40000 ALTER TABLE `orders` DISABLE KEYS */;
--;
INSERT INTO `orders` VALUES (1,'a\0b\n\r\\\'\"\Z','é',NULL,-1.50,1e10,'2020-01-01 00:00:00','{\"a\": [1, 2]}',0x4D7953514C,_binary 'x\0y'),(2,'','',NULL,0,0,NULL,NULL,'',_binary '');
--;
/*!40000 ALTER TABLE `orders` ENABLE KEYS */;
--;
UNLOCK TABLES;
--;
/*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES' */ ;
--;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`localhost`*/ /*!50003 TRIGGER `orders_bi` BEFORE INSERT ON `orders` FOR EACH ROW BEGIN
  IF NEW.total IS NULL THEN SET NEW.total = 0; END IF;
END */;
--;
/*!50106 CREATE*/ /*!50117 DEFINER=`root`@`%`*/ /*!50106 EVENT `purge` ON SCHEDULE EVERY 1 DAY STARTS '2026-01-01 00:00:00' ON COMPLETION NOT PRESERVE ENABLE DO DELETE FROM `orders` WHERE `created` < now() - INTERVAL 1 YEAR */ ;
--;
CREATE DEFINER=`root`@`localhost` FUNCTION `tax`(amount DECIMAL(12,2)) RETURNS decimal(12,2)
    READS SQL DATA
    DETERMINISTIC
RETURN amount * 0.2 ;
--;
CREATE DEFINER=`root`@`localhost` PROCEDURE `report`(IN since DATE, OUT n INT)
    SQL SECURITY INVOKER
    COMMENT 'a report'
BEGIN
  DECLARE done INT DEFAULT FALSE;
  DECLARE v_id BIGINT;
  DECLARE cur CURSOR FOR SELECT id FROM orders WHERE created >= since;
  DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = TRUE;
  SET n = 0;
  OPEN cur;
  read_loop: LOOP
    FETCH cur INTO v_id;
    IF done THEN LEAVE read_loop; END IF;
    SET n = n + 1;
  END LOOP;
  CLOSE cur;
END ;
--;
/*!50001 DROP VIEW IF EXISTS `open_orders`*/;
--;
/*!50001 CREATE VIEW `open_orders` AS SELECT 
 1 AS `id`,
 1 AS `total`*/;
--;
/*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */
/*!50001 VIEW `open_orders` AS select `o`.`id` AS `id`,`o`.`total` AS `total` from (`orders` `o` left join `customers` `c` on((`c`.`id` = `o`.`customer`))) where ((`o`.`total` > 0) and (0 <> `c`.`active`)) */
/*!50002 WITH CASCADED CHECK OPTION */;
--;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;
--;
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
--;
SHOW TRIGGERS LIKE 'orders'
--;
SHOW FUNCTION STATUS WHERE Db = 'shop'
--;
SELECT LOGFILE_GROUP_NAME, FILE_NAME, TOTAL_EXTENTS, INITIAL_SIZE, ENGINE, EXTRA FROM INFORMATION_SCHEMA.FILES WHERE ENGINE = 'ndbcluster'
--;
SELECT /*!40001 SQL_NO_CACHE */ `id`, `code` FROM `orders`
--;
SELECT COLUMN_NAME,                       JSON_EXTRACT(HISTOGRAM, '$."number-of-buckets-specified"')                FROM information_schema.COLUMN_STATISTICS                WHERE SCHEMA_NAME = 'shop' AND TABLE_NAME = 'orders'
--;
/*!80002 ANALYZE TABLE `orders` UPDATE HISTOGRAM ON `code` WITH 100 BUCKETS */;
--;
FLUSH /*!40101 LOCAL */ TABLES
--;
FLUSH TABLES WITH READ LOCK
--;
SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ
--;
START TRANSACTION /*!40100 WITH CONSISTENT SNAPSHOT */
--;
show create database if not exists `shop`
