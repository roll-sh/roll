CREATE DATABASE `tools`;
s1: USE `tools`;
s1: select @@version_comment limit 1;
s1: CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, s VARCHAR(20) DEFAULT 'x', b BLOB, d DECIMAL(5,2), f FLOAT, t TIMESTAMP NULL, j JSON, e ENUM('q','r'), g INT AS (d * 2) VIRTUAL, bt BIT(3), KEY (s)) COMMENT='it''s';
s1: INSERT INTO a (s, b, d, f, t, j, e, bt) VALUES ('it''s\n', x'00ff27', 1.5, 0.1, '2024-01-01 00:00:00', '{"a": [1, "é"]}', 'q', 5), (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
s1: CREATE TABLE b (id INT PRIMARY KEY, a_id INT, CONSTRAINT ba FOREIGN KEY (a_id) REFERENCES a (id) ON DELETE CASCADE);
s1: INSERT INTO b VALUES (1, 1);
s1: CREATE VIEW v AS SELECT a.id, s FROM a JOIN b ON b.a_id = a.id;
DELIMITER //
s1: CREATE TRIGGER tr BEFORE INSERT ON b FOR EACH ROW BEGIN SET NEW.a_id = COALESCE(NEW.a_id, 1); END//
DELIMITER ;
DELIMITER //
s1: CREATE PROCEDURE p(IN x INT) BEGIN SELECT x; END//
DELIMITER ;
DELIMITER //
s1: CREATE FUNCTION fn(x INT) RETURNS INT DETERMINISTIC RETURN x + 1//
DELIMITER ;
DELIMITER //
s1: CREATE EVENT ev ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM b//
DELIMITER ;
s1 leaves;
s2: /*!40100 SET @@SQL_MODE='' */;
s2: /*!40103 SET TIME_ZONE='+00:00' */;
s2: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s2: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
s2: SET @@SESSION.terminology_use_previous = NONE;
s2: SHOW VARIABLES LIKE 'gtid_mode';
s2: SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ;
s2: START TRANSACTION /*!40100 WITH CONSISTENT SNAPSHOT */;
s2: UNLOCK TABLES;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SELECT LOGFILE_GROUP_NAME, FILE_NAME, TOTAL_EXTENTS, INITIAL_SIZE, ENGINE, EXTRA FROM INFORMATION_SCHEMA.FILES WHERE ENGINE = 'ndbcluster' AND FILE_TYPE = 'UNDO LOG' AND FILE_NAME IS NOT NULL AND LOGFILE_GROUP_NAME IS NOT NULL AND LOGFILE_GROUP_NAME IN (SELECT DISTINCT LOGFILE_GROUP_NAME FROM INFORMATION_SCHEMA.FILES WHERE ENGINE = 'ndbcluster' AND FILE_TYPE = 'DATAFILE' AND TABLESPACE_NAME IN (SELECT DISTINCT TABLESPACE_NAME FROM INFORMATION_SCHEMA.PARTITIONS WHERE TABLE_SCHEMA IN ('tools'))) GROUP BY LOGFILE_GROUP_NAME, FILE_NAME, ENGINE, TOTAL_EXTENTS, INITIAL_SIZE ORDER BY LOGFILE_GROUP_NAME;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SELECT DISTINCT TABLESPACE_NAME, FILE_NAME, LOGFILE_GROUP_NAME, EXTENT_SIZE, INITIAL_SIZE, ENGINE FROM INFORMATION_SCHEMA.FILES WHERE FILE_TYPE = 'DATAFILE' AND TABLESPACE_NAME IN (SELECT DISTINCT TABLESPACE_NAME FROM INFORMATION_SCHEMA.PARTITIONS WHERE TABLE_SCHEMA IN ('tools')) ORDER BY TABLESPACE_NAME, LOGFILE_GROUP_NAME;
s2: SHOW VARIABLES LIKE 'ndbinfo\_version';
s2: USE `tools`;
s2: SAVEPOINT sp;
s2: show tables;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: show table status like 'a';
s2: SET SQL_QUOTE_SHOW_CREATE=1;
s2: SET SESSION character_set_results = 'binary';
s2: show create table `a`;
s2: SET SESSION character_set_results = 'utf8mb4';
s2: show fields from `a`;
s2: show fields from `a`;
s2: SELECT /*!40001 SQL_NO_CACHE */ * FROM `a`;
s2: SET SESSION character_set_results = 'binary';
s2: use `tools`;
s2: select @@collation_database;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SHOW TRIGGERS LIKE 'a';
s2: SET SESSION character_set_results = 'utf8mb4';
s2: SELECT COLUMN_NAME,                       JSON_EXTRACT(HISTOGRAM, '$."number-of-buckets-specified"')                FROM information_schema.COLUMN_STATISTICS                WHERE SCHEMA_NAME = 'tools' AND TABLE_NAME = 'a';
s2: ROLLBACK TO SAVEPOINT sp;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: show table status like 'b';
s2: SET SQL_QUOTE_SHOW_CREATE=1;
s2: show create table `b`;
s2: show fields from `b`;
s2: show fields from `b`;
s2: SELECT /*!40001 SQL_NO_CACHE */ * FROM `b`;
s2: use `tools`;
s2: select @@collation_database;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SHOW TRIGGERS LIKE 'b';
-- volatile: created
s2: SHOW CREATE TRIGGER `tr`;
s2: SELECT COLUMN_NAME,                       JSON_EXTRACT(HISTOGRAM, '$."number-of-buckets-specified"')                FROM information_schema.COLUMN_STATISTICS                WHERE SCHEMA_NAME = 'tools' AND TABLE_NAME = 'b';
s2: ROLLBACK TO SAVEPOINT sp;
s2: SET SQL_QUOTE_SHOW_CREATE=1;
s2: show create table `v`;
s2: SHOW FIELDS FROM `v`;
s2: use `tools`;
s2: ROLLBACK TO SAVEPOINT sp;
s2: RELEASE SAVEPOINT sp;
s2: use `tools`;
s2: SHOW CREATE EVENT `ev`;
s2: use `tools`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SHOW FUNCTION STATUS WHERE Db = 'tools';
s2: SHOW CREATE FUNCTION `fn`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s2: SHOW PROCEDURE STATUS WHERE Db = 'tools';
s2: SHOW CREATE PROCEDURE `p`;
s2: USE `tools`;
s2: show tables;
s2: SHOW CREATE TABLE `a`;
s2: SHOW CREATE TABLE `b`;
s2: SHOW CREATE TABLE `v`;
s2: SELECT CHECK_OPTION, DEFINER, SECURITY_TYPE,        CHARACTER_SET_CLIENT, COLLATION_CONNECTION FROM information_schema.views WHERE table_name='v' AND table_schema='tools';
s2 leaves;
s3: /*!40100 SET @@SQL_MODE='' */;
s3: /*!40103 SET TIME_ZONE='+00:00' */;
s3: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s3: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s3: SELECT LOGFILE_GROUP_NAME, FILE_NAME, TOTAL_EXTENTS, INITIAL_SIZE, ENGINE, EXTRA FROM INFORMATION_SCHEMA.FILES WHERE ENGINE = 'ndbcluster' AND FILE_TYPE = 'UNDO LOG' AND FILE_NAME IS NOT NULL AND LOGFILE_GROUP_NAME IS NOT NULL AND LOGFILE_GROUP_NAME IN (SELECT DISTINCT LOGFILE_GROUP_NAME FROM INFORMATION_SCHEMA.FILES WHERE ENGINE = 'ndbcluster' AND FILE_TYPE = 'DATAFILE' AND TABLESPACE_NAME IN (SELECT DISTINCT TABLESPACE_NAME FROM INFORMATION_SCHEMA.PARTITIONS WHERE TABLE_SCHEMA IN ('tools'))) GROUP BY LOGFILE_GROUP_NAME, FILE_NAME, ENGINE, TOTAL_EXTENTS, INITIAL_SIZE ORDER BY LOGFILE_GROUP_NAME;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s3: SELECT DISTINCT TABLESPACE_NAME, FILE_NAME, LOGFILE_GROUP_NAME, EXTENT_SIZE, INITIAL_SIZE, ENGINE FROM INFORMATION_SCHEMA.FILES WHERE FILE_TYPE = 'DATAFILE' AND TABLESPACE_NAME IN (SELECT DISTINCT TABLESPACE_NAME FROM INFORMATION_SCHEMA.PARTITIONS WHERE TABLE_SCHEMA IN ('tools')) ORDER BY TABLESPACE_NAME, LOGFILE_GROUP_NAME;
s3: USE `tools`;
s3: LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */;
s3: SET SQL_QUOTE_SHOW_CREATE=1;
s3: SET SESSION character_set_results = 'binary';
s3: show create table `a`;
s3: SET SESSION character_set_results = 'utf8mb4';
s3: SET SESSION character_set_results = 'binary';
s3: use `tools`;
s3: SET SESSION character_set_results = 'utf8mb4';
s3: SET SQL_QUOTE_SHOW_CREATE=1;
s3: show create table `b`;
s3: use `tools`;
-- volatile: created
s3: SHOW CREATE TRIGGER `tr`;
s3: SET SQL_QUOTE_SHOW_CREATE=1;
s3: show create table `v`;
s3: SHOW FIELDS FROM `v`;
s3: use `tools`;
s3: UNLOCK TABLES;
s3: USE `tools`;
s3: LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */;
s3: SHOW CREATE TABLE `a`;
s3: SHOW CREATE TABLE `b`;
s3: SHOW CREATE TABLE `v`;
s3: SELECT CHECK_OPTION, DEFINER, SECURITY_TYPE,        CHARACTER_SET_CLIENT, COLLATION_CONNECTION FROM information_schema.views WHERE table_name='v' AND table_schema='tools';
s3: UNLOCK TABLES;
s3 leaves;
s4: /*!40100 SET @@SQL_MODE='' */;
s4: /*!40103 SET TIME_ZONE='+00:00' */;
s4: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s4: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
s4: USE `tools`;
s4: SHOW TABLES LIKE 'a';
s4: LOCK TABLES `a` READ /*!32311 LOCAL */;
s4: SET SQL_QUOTE_SHOW_CREATE=1;
s4: SET SESSION character_set_results = 'binary';
s4: SET SESSION character_set_results = 'utf8mb4';
s4: SELECT /*!40001 SQL_NO_CACHE */ * FROM `a`;
s4: SET SESSION character_set_results = 'binary';
s4: use `tools`;
s4: SET SESSION character_set_results = 'utf8mb4';
s4: UNLOCK TABLES;
s4 leaves;
s5: /*!40100 SET @@SQL_MODE='' */;
s5: /*!40103 SET TIME_ZONE='+00:00' */;
s5: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s5: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
s5: USE `tools`;
s5: SHOW CREATE DATABASE IF NOT EXISTS `tools`;
s5: SET SQL_QUOTE_SHOW_CREATE=1;
s5: SET SESSION character_set_results = 'binary';
s5: SET SESSION character_set_results = 'utf8mb4';
s5: SET SESSION character_set_results = 'binary';
s5: use `tools`;
s5: SET SESSION character_set_results = 'utf8mb4';
s5: SET SQL_QUOTE_SHOW_CREATE=1;
s5: SELECT /*!40001 SQL_NO_CACHE */ * FROM `b`;
s5: use `tools`;
s5: SET SQL_QUOTE_SHOW_CREATE=1;
s5: use `tools`;
s5: USE `tools`;
s5 leaves;
s6: /*!40100 SET @@SQL_MODE='' */;
s6: /*!40103 SET TIME_ZONE='+00:00' */;
s6: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s6: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
s6: USE `tools`;
s6: LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */;
s6: SET SQL_QUOTE_SHOW_CREATE=1;
s6: SET SESSION character_set_results = 'binary';
s6: SET SESSION character_set_results = 'utf8mb4';
s6 leaves;
s7: select @@version_comment limit 1;
s7: CREATE DATABASE tools_copy;
s7 leaves;
s8: USE `tools_copy`;
s8: -- MySQL dump 10.13  Distrib 8.4.13, for Linux (x86_64);
s8: --;
s8: -- Host: 127.0.0.1    Database: tools;
s8: -- ------------------------------------------------------;
s8: -- Server version	8.4.13;
s8: /*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
s8: /*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
s8: /*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
s8: /*!50503 SET NAMES utf8mb4 */;
s8: /*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
s8: /*!40103 SET TIME_ZONE='+00:00' */;
s8: /*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
s8: /*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
s8: /*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
s8: /*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;
s8: --;
s8: -- Table structure for table `a`;
s8: --;
s8: DROP TABLE IF EXISTS `a`;
s8: /*!40101 SET @saved_cs_client     = @@character_set_client */;
s8: /*!50503 SET character_set_client = utf8mb4 */;
s8: CREATE TABLE `a` (
  `id` int NOT NULL AUTO_INCREMENT,
  `s` varchar(20) DEFAULT 'x',
  `b` blob,
  `d` decimal(5,2) DEFAULT NULL,
  `f` float DEFAULT NULL,
  `t` timestamp NULL DEFAULT NULL,
  `j` json DEFAULT NULL,
  `e` enum('q','r') DEFAULT NULL,
  `g` int GENERATED ALWAYS AS ((`d` * 2)) VIRTUAL,
  `bt` bit(3) DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `s` (`s`)
) ENGINE=InnoDB AUTO_INCREMENT=3 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci COMMENT='it''s';
s8: /*!40101 SET character_set_client = @saved_cs_client */;
s8: --;
s8: -- Dumping data for table `a`;
s8: --;
s8: LOCK TABLES `a` WRITE;
s8: /*!40000 ALTER TABLE `a` DISABLE KEYS */;
s8: INSERT INTO `a` (`id`, `s`, `b`, `d`, `f`, `t`, `j`, `e`, `bt`) VALUES (1,'it\'s\n',_binary '\0?\'',1.50,0.1,'2024-01-01 00:00:00','{\"a\": [1, \"é\"]}','q',_binary ''),(2,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL);
s8: /*!40000 ALTER TABLE `a` ENABLE KEYS */;
s8: UNLOCK TABLES;
s8: --;
s8: -- Table structure for table `b`;
s8: --;
s8: DROP TABLE IF EXISTS `b`;
s8: /*!40101 SET @saved_cs_client     = @@character_set_client */;
s8: /*!50503 SET character_set_client = utf8mb4 */;
s8: CREATE TABLE `b` (
  `id` int NOT NULL,
  `a_id` int DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `ba` (`a_id`),
  CONSTRAINT `ba` FOREIGN KEY (`a_id`) REFERENCES `a` (`id`) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
s8: /*!40101 SET character_set_client = @saved_cs_client */;
s8: --;
s8: -- Dumping data for table `b`;
s8: --;
s8: LOCK TABLES `b` WRITE;
s8: /*!40000 ALTER TABLE `b` DISABLE KEYS */;
s8: INSERT INTO `b` VALUES (1,1);
s8: /*!40000 ALTER TABLE `b` ENABLE KEYS */;
s8: UNLOCK TABLES;
s8: /*!50003 SET @saved_cs_client      = @@character_set_client */;
s8: /*!50003 SET @saved_cs_results     = @@character_set_results */;
s8: /*!50003 SET @saved_col_connection = @@collation_connection */;
s8: /*!50003 SET character_set_client  = utf8mb4 */;
s8: /*!50003 SET character_set_results = utf8mb4 */;
s8: /*!50003 SET collation_connection  = utf8mb4_0900_ai_ci */;
s8: /*!50003 SET @saved_sql_mode       = @@sql_mode */;
s8: /*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */;
s8: /*!50003 CREATE*/ /*!50017 DEFINER=`tools`@`%`*/ /*!50003 TRIGGER `tr` BEFORE INSERT ON `b` FOR EACH ROW BEGIN SET NEW.a_id = COALESCE(NEW.a_id, 1); END */;
s8: /*!50003 SET sql_mode              = @saved_sql_mode */;
s8: /*!50003 SET character_set_client  = @saved_cs_client */;
s8: /*!50003 SET character_set_results = @saved_cs_results */;
s8: /*!50003 SET collation_connection  = @saved_col_connection */;
s8: --;
s8: -- Temporary view structure for view `v`;
s8: --;
s8: DROP TABLE IF EXISTS `v`;
s8: /*!50001 DROP VIEW IF EXISTS `v`*/;
s8: SET @saved_cs_client     = @@character_set_client;
s8: /*!50503 SET character_set_client = utf8mb4 */;
s8: /*!50001 CREATE VIEW `v` AS SELECT 
 1 AS `id`,
 1 AS `s`*/;
s8: SET character_set_client = @saved_cs_client;
s8: --;
s8: -- Dumping events for database 'tools';
s8: --;
s8: /*!50106 SET @save_time_zone= @@TIME_ZONE */;
s8: /*!50106 DROP EVENT IF EXISTS `ev` */;
s8: /*!50003 SET @saved_cs_client      = @@character_set_client */;
s8: /*!50003 SET @saved_cs_results     = @@character_set_results */;
s8: /*!50003 SET @saved_col_connection = @@collation_connection */;
s8: /*!50003 SET character_set_client  = utf8mb4 */;
s8: /*!50003 SET character_set_results = utf8mb4 */;
s8: /*!50003 SET collation_connection  = utf8mb4_0900_ai_ci */;
s8: /*!50003 SET @saved_sql_mode       = @@sql_mode */;
s8: /*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */;
s8: /*!50003 SET @saved_time_zone      = @@time_zone */;
s8: /*!50003 SET time_zone             = 'SYSTEM' */;
s8: /*!50106 CREATE*/ /*!50117 DEFINER=`tools`@`%`*/ /*!50106 EVENT `ev` ON SCHEDULE EVERY 1 DAY STARTS '2026-12-26 08:51:30' ON COMPLETION NOT PRESERVE DISABLE DO DELETE FROM b */;
s8: /*!50003 SET time_zone             = @saved_time_zone */;
s8: /*!50003 SET sql_mode              = @saved_sql_mode */;
s8: /*!50003 SET character_set_client  = @saved_cs_client */;
s8: /*!50003 SET character_set_results = @saved_cs_results */;
s8: /*!50003 SET collation_connection  = @saved_col_connection */;
s8: /*!50106 SET TIME_ZONE= @save_time_zone */;
s8: --;
s8: -- Dumping routines for database 'tools';
s8: --;
s8: /*!50003 DROP FUNCTION IF EXISTS `fn` */;
s8: /*!50003 SET @saved_cs_client      = @@character_set_client */;
s8: /*!50003 SET @saved_cs_results     = @@character_set_results */;
s8: /*!50003 SET @saved_col_connection = @@collation_connection */;
s8: /*!50003 SET character_set_client  = utf8mb4 */;
s8: /*!50003 SET character_set_results = utf8mb4 */;
s8: /*!50003 SET collation_connection  = utf8mb4_0900_ai_ci */;
s8: /*!50003 SET @saved_sql_mode       = @@sql_mode */;
s8: /*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */;
DELIMITER //
s8: CREATE DEFINER=`tools`@`%` FUNCTION `fn`(x INT) RETURNS int
    DETERMINISTIC
RETURN x + 1//
DELIMITER ;
s8: /*!50003 SET sql_mode              = @saved_sql_mode */;
s8: /*!50003 SET character_set_client  = @saved_cs_client */;
s8: /*!50003 SET character_set_results = @saved_cs_results */;
s8: /*!50003 SET collation_connection  = @saved_col_connection */;
s8: /*!50003 DROP PROCEDURE IF EXISTS `p` */;
s8: /*!50003 SET @saved_cs_client      = @@character_set_client */;
s8: /*!50003 SET @saved_cs_results     = @@character_set_results */;
s8: /*!50003 SET @saved_col_connection = @@collation_connection */;
s8: /*!50003 SET character_set_client  = utf8mb4 */;
s8: /*!50003 SET character_set_results = utf8mb4 */;
s8: /*!50003 SET collation_connection  = utf8mb4_0900_ai_ci */;
s8: /*!50003 SET @saved_sql_mode       = @@sql_mode */;
s8: /*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */;
DELIMITER //
s8: CREATE DEFINER=`tools`@`%` PROCEDURE `p`(IN x INT)
BEGIN SELECT x; END//
DELIMITER ;
s8: /*!50003 SET sql_mode              = @saved_sql_mode */;
s8: /*!50003 SET character_set_client  = @saved_cs_client */;
s8: /*!50003 SET character_set_results = @saved_cs_results */;
s8: /*!50003 SET collation_connection  = @saved_col_connection */;
s8: --;
s8: -- Final view structure for view `v`;
s8: --;
s8: /*!50001 DROP VIEW IF EXISTS `v`*/;
s8: /*!50001 SET @saved_cs_client          = @@character_set_client */;
s8: /*!50001 SET @saved_cs_results         = @@character_set_results */;
s8: /*!50001 SET @saved_col_connection     = @@collation_connection */;
s8: /*!50001 SET character_set_client      = utf8mb4 */;
s8: /*!50001 SET character_set_results     = utf8mb4 */;
s8: /*!50001 SET collation_connection      = utf8mb4_0900_ai_ci */;
s8: /*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`tools`@`%` SQL SECURITY DEFINER */
/*!50001 VIEW `v` AS select `a`.`id` AS `id`,`a`.`s` AS `s` from (`a` join `b` on((`b`.`a_id` = `a`.`id`))) */;
s8: /*!50001 SET character_set_client      = @saved_cs_client */;
s8: /*!50001 SET character_set_results     = @saved_cs_results */;
s8: /*!50001 SET collation_connection      = @saved_col_connection */;
s8: /*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;
s8: /*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
s8: /*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
s8: /*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
s8: /*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
s8: /*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
s8: /*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
s8: /*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;
s8: -- Dump completed on 2026-12-26  8:51:36;
s8 leaves;
s9: /*!40100 SET @@SQL_MODE='' */;
s9: /*!40103 SET TIME_ZONE='+00:00' */;
s9: /*!80000 SET SESSION information_schema_stats_expiry=0 */;
s9: SET SESSION NET_READ_TIMEOUT= 86400, SESSION NET_WRITE_TIMEOUT= 86400;
s9: SET @@SESSION.terminology_use_previous = NONE;
s9: USE `tools_copy`;
s9: LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */;
s9: SET SQL_QUOTE_SHOW_CREATE=1;
s9: SET SESSION character_set_results = 'binary';
s9: SET SESSION character_set_results = 'utf8mb4';
s9: SET SESSION character_set_results = 'binary';
s9: use `tools_copy`;
s9: SET SESSION character_set_results = 'utf8mb4';
s9: SET SQL_QUOTE_SHOW_CREATE=1;
s9: use `tools_copy`;
s9: SET SQL_QUOTE_SHOW_CREATE=1;
s9: use `tools_copy`;
s9: use `tools_copy`;
s9: SHOW CREATE EVENT `ev`;
s9: LOCK TABLES mysql.proc READ;
s9: use `tools_copy`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s9: SHOW FUNCTION STATUS WHERE Db = 'tools_copy';
s9: SHOW CREATE FUNCTION `fn`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s9: SHOW PROCEDURE STATUS WHERE Db = 'tools_copy';
s9: SHOW CREATE PROCEDURE `p`;
s9: UNLOCK TABLES;
s9: UNLOCK TABLES;
s9: USE `tools_copy`;
s9: LOCK TABLES `a` READ /*!32311 LOCAL */,`b` READ /*!32311 LOCAL */,`v` READ /*!32311 LOCAL */;
s9: UNLOCK TABLES;
s9 leaves;
s10: show databases;
s10 leaves;
s11: USE `tools`;
s11: USE `tools`;
s11 leaves;
s12: USE `tools`;
s12: USE `tools`;
s12: show /*!32332 FULL */ columns from `a`;
s12 leaves;
s13: USE `tools`;
-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts
s13: show table status from `tools`;
s13 leaves;
s14: USE `tools`;
s14: SHOW /*!50002 FULL*/ TABLES;
s14: USE `tools`;
s14: CHECK TABLE `a`;
s14: CHECK TABLE `b`;
s14 leaves;
s15 leaves;
s16: show /*!40003 GLOBAL */ variables;
s16 leaves;
s17: USE `tools`;
s17: select DATABASE(), USER() limit 1;
s17: select @@character_set_client, @@character_set_connection, @@character_set_server, @@character_set_database limit 1;
s17: describe a;
s17: help 'select';
s17 leaves;
s18: USE `tools`;
s18: USE `tools`;
s18: /*!40101 set @@character_set_database=binary */;
s18 leaves;
