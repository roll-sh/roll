-- phpMyAdmin SQL Dump
-- version 5.2.3
-- https://www.phpmyadmin.net/
--
-- Host: roll-dumps-1483034-db
-- Generation Time: Dec 26, 2026 at 03:38 PM
-- Server version: 8.0.46
-- PHP Version: 8.3.38

SET SQL_MODE = "NO_AUTO_VALUE_ON_ZERO";
START TRANSACTION;
SET time_zone = "+00:00";


/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
/*!40101 SET NAMES utf8mb4 */;

--
-- Database: `shop`
--
CREATE DATABASE IF NOT EXISTS `shop` DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
USE `shop`;

DELIMITER $$
--
-- Procedures
--
DROP PROCEDURE IF EXISTS `total_of`$$
CREATE DEFINER=`root`@`%` PROCEDURE `total_of` (IN `who` INT, OUT `sum` DECIMAL(12,2))  READS SQL DATA BEGIN
  SELECT COALESCE(SUM(net), 0) INTO sum FROM orders WHERE customer = who;
END$$

--
-- Functions
--
DROP FUNCTION IF EXISTS `with_vat`$$
CREATE DEFINER=`root`@`%` FUNCTION `with_vat` (`n` DECIMAL(10,2)) RETURNS DECIMAL(10,2) DETERMINISTIC COMMENT 'it''s simple' RETURN n * 1.2$$

DELIMITER ;

-- --------------------------------------------------------

--
-- Table structure for table `customers`
--

DROP TABLE IF EXISTS `customers`;
CREATE TABLE IF NOT EXISTS `customers` (
  `id` int UNSIGNED NOT NULL AUTO_INCREMENT,
  `name` varchar(100) COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT '',
  `email` varchar(190) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT NULL,
  `kind` enum('person','company','it''s') COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT 'person',
  `tags` set('a','b','c') COLLATE utf8mb4_unicode_ci DEFAULT NULL,
  `bio` text COLLATE utf8mb4_unicode_ci,
  `photo` longblob,
  `born` date DEFAULT NULL,
  `seen` datetime(6) DEFAULT NULL,
  `made` timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
  `wake` time(3) DEFAULT NULL,
  `y` year DEFAULT NULL,
  `balance` decimal(12,2) NOT NULL DEFAULT '0.00',
  `ratio` double DEFAULT NULL,
  `small` float DEFAULT NULL,
  `bits` bit(5) DEFAULT b'101',
  `active` tinyint(1) NOT NULL DEFAULT '1',
  `raw` binary(4) DEFAULT NULL,
  `key16` varbinary(16) DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `email` (`email`),
  KEY `name_born` (`name`(10),`born`)
) ENGINE=InnoDB AUTO_INCREMENT=8 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci COMMENT='who buys; it''s "them"';

--
-- Dumping data for table `customers`
--

INSERT INTO `customers` (`id`, `name`, `email`, `kind`, `tags`, `bio`, `photo`, `born`, `seen`, `made`, `wake`, `y`, `balance`, `ratio`, `small`, `bits`, `active`, `raw`, `key16`) VALUES
(1, 'Ada', 'ada@example.com', 'person', 'a,c', 'O\'Brien said \"hi\"\\ and\nleft;\r\n-- not a comment /* nor this */ 100% _x', 0x000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff, '1815-12-10', '2020-02-29 23:59:59.123456', '2020-01-01 10:00:00', '-12:30:01.500', '2020', 12345678.90, 0.1, 1.5, b'10101', 1, 0x61620000, 0x00ff00),
(2, 'Zoë 🎉 漢字', NULL, 'it\'s', '', '', '', '0000-00-00', '1000-01-01 00:00:00.000000', '2021-06-15 12:00:00', '838:59:59.000', '1901', -0.01, -1.7976931348623157e308, 3.40282e38, b'00000', 0, 0x00000000, ''),
(7, 'NULL', 'x@y', 'company', NULL, NULL, NULL, NULL, NULL, '1970-01-02 00:00:00', NULL, NULL, 0.00, NULL, NULL, NULL, 1, NULL, NULL);

-- --------------------------------------------------------

--
-- Table structure for table `orders`
--

DROP TABLE IF EXISTS `orders`;
CREATE TABLE IF NOT EXISTS `orders` (
  `id` bigint NOT NULL AUTO_INCREMENT,
  `customer` int UNSIGNED NOT NULL,
  `net` decimal(10,2) NOT NULL,
  `vat` decimal(4,3) NOT NULL DEFAULT '0.200',
  `gross` decimal(12,2) GENERATED ALWAYS AS ((`net` * (1 + `vat`))) VIRTUAL,
  `cents` bigint GENERATED ALWAYS AS ((`net` * 100)) STORED,
  `note` varchar(200) CHARACTER SET latin1 COLLATE latin1_swedish_ci DEFAULT NULL COMMENT 'say; what',
  `data` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `customer` (`customer`),
  KEY `cents` (`cents`)
) ENGINE=InnoDB AUTO_INCREMENT=1006 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci ROW_FORMAT=DYNAMIC;

--
-- Dumping data for table `orders`
--

INSERT INTO `orders` (`id`, `customer`, `net`, `vat`, `note`, `data`) VALUES
(1000, 1, 10.00, 0.200, 'cafxE9? é', '{\"a\": [1, 2.5, null, \"é\\n\"], \"b\": {\"c\": true}}'),
(1001, 1, 0.05, 0.200, NULL, NULL),
(1005, 7, 99.99, 0.200, 'x', '[]');

--
-- Triggers `orders`
--
DROP TRIGGER IF EXISTS `orders_ai`;
DELIMITER $$
CREATE TRIGGER `orders_ai` AFTER INSERT ON `orders` FOR EACH ROW INSERT INTO log VALUES (CONCAT('order ', NEW.id))
$$
DELIMITER ;
DROP TRIGGER IF EXISTS `orders_bi`;
DELIMITER $$
CREATE TRIGGER `orders_bi` BEFORE INSERT ON `orders` FOR EACH ROW BEGIN
  
  IF NEW.net < 0 THEN SET NEW.net = 0; END IF;
END
$$
DELIMITER ;

-- --------------------------------------------------------

--
-- Table structure for table `legacy`
--

DROP TABLE IF EXISTS `legacy`;
CREATE TABLE IF NOT EXISTS `legacy` (
  `code` int(8) UNSIGNED ZEROFILL NOT NULL,
  `at` datetime NOT NULL DEFAULT '0000-00-00 00:00:00',
  `what` char(10) NOT NULL DEFAULT '',
  KEY `code` (`code`)
) ENGINE=MyISAM DEFAULT CHARSET=latin1;

--
-- Dumping data for table `legacy`
--

INSERT INTO `legacy` (`code`, `at`, `what`) VALUES
(00000042, '0000-00-00 00:00:00', 'old'),
(00000042, '2001-02-03 04:05:06', 'é'),
(99999999, '2010-10-10 10:10:10', '');

-- --------------------------------------------------------

--
-- Table structure for table `log`
--

DROP TABLE IF EXISTS `log`;
CREATE TABLE IF NOT EXISTS `log` (
  `what` varchar(100) COLLATE utf8mb4_unicode_ci DEFAULT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- --------------------------------------------------------

--
-- Table structure for table `empty_one`
--

DROP TABLE IF EXISTS `empty_one`;
CREATE TABLE IF NOT EXISTS `empty_one` (
  `id` int NOT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- --------------------------------------------------------

--
-- Stand-in structure for view `totals`
-- (See below for the actual view)
--
DROP VIEW IF EXISTS `totals`;
CREATE TABLE IF NOT EXISTS `totals` (
`id` int unsigned
,`name` varchar(100)
,`total` decimal(32,2)
);

-- --------------------------------------------------------

--
-- Stand-in structure for view `a_top`
-- (See below for the actual view)
--
DROP VIEW IF EXISTS `a_top`;
CREATE TABLE IF NOT EXISTS `a_top` (
`name` varchar(100)
,`total` decimal(32,2)
);

-- --------------------------------------------------------

--
-- Stand-in structure for view `people`
-- (See below for the actual view)
--
DROP VIEW IF EXISTS `people`;
CREATE TABLE IF NOT EXISTS `people` (
`id` int unsigned
,`name` varchar(100)
);

--
-- Indexes for dumped tables
--

--
-- Indexes for table `customers`
--
ALTER TABLE `customers` ADD FULLTEXT KEY `about` (`name`,`bio`);

-- --------------------------------------------------------

--
-- Structure for view `totals`
--
DROP TABLE IF EXISTS `totals`;

DROP VIEW IF EXISTS `totals`;
CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `totals`  AS SELECT `c`.`id` AS `id`, `c`.`name` AS `name`, sum(`o`.`net`) AS `total` FROM (`customers` `c` join `orders` `o` on((`o`.`customer` = `c`.`id`))) GROUP BY `c`.`id`, `c`.`name` ;

-- --------------------------------------------------------

--
-- Structure for view `a_top`
--
DROP TABLE IF EXISTS `a_top`;

DROP VIEW IF EXISTS `a_top`;
CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `a_top`  AS SELECT `totals`.`name` AS `name`, `totals`.`total` AS `total` FROM `totals` WHERE (`totals`.`total` > 1) ;

-- --------------------------------------------------------

--
-- Structure for view `people`
--
DROP TABLE IF EXISTS `people`;

DROP VIEW IF EXISTS `people`;
CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY INVOKER VIEW `people`  AS SELECT `customers`.`id` AS `id`, `customers`.`name` AS `name` FROM `customers` WHERE (`customers`.`kind` = 'person')WITH CASCADED CHECK OPTION  ;

--
-- Constraints for dumped tables
--

--
-- Constraints for table `orders`
--
ALTER TABLE `orders`
  ADD CONSTRAINT `orders_customer` FOREIGN KEY (`customer`) REFERENCES `customers` (`id`) ON DELETE CASCADE ON UPDATE CASCADE;

DELIMITER $$
--
-- Events
--
DROP EVENT IF EXISTS `nightly`$$
CREATE DEFINER=`root`@`%` EVENT `nightly` ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' ON COMPLETION PRESERVE DISABLE DO DELETE FROM log$$

DELIMITER ;
COMMIT;

/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
