-- The columns of information_schema's tables, as a real 8.4.13 describes them (information_schema.columns).
-- Its collation for names that compare without case, utf8mb3_tolower_ci, is utf8mb3_general_ci here.
CREATE TABLE SCHEMATA (
  `CATALOG_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `SCHEMA_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `DEFAULT_CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DEFAULT_COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `SQL_PATH` varbinary(0),
  `DEFAULT_ENCRYPTION` enum('NO','YES') COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE TABLES (
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_TYPE` enum('BASE TABLE','VIEW','SYSTEM VIEW') COLLATE utf8mb3_bin NOT NULL,
  `ENGINE` varchar(64) COLLATE utf8mb3_general_ci,
  `VERSION` int,
  `ROW_FORMAT` enum('Fixed','Dynamic','Compressed','Redundant','Compact','Paged') COLLATE utf8mb3_bin,
  `TABLE_ROWS` bigint unsigned,
  `AVG_ROW_LENGTH` bigint unsigned,
  `DATA_LENGTH` bigint unsigned,
  `MAX_DATA_LENGTH` bigint unsigned,
  `INDEX_LENGTH` bigint unsigned,
  `DATA_FREE` bigint unsigned,
  `AUTO_INCREMENT` bigint unsigned,
  `CREATE_TIME` timestamp NOT NULL,
  `UPDATE_TIME` datetime,
  `CHECK_TIME` datetime,
  `TABLE_COLLATION` varchar(64) COLLATE utf8mb3_general_ci,
  `CHECKSUM` bigint,
  `CREATE_OPTIONS` varchar(256) COLLATE utf8mb3_general_ci,
  `TABLE_COMMENT` text COLLATE utf8mb3_general_ci
);
CREATE TABLE COLUMNS (
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `ORDINAL_POSITION` int unsigned NOT NULL,
  `COLUMN_DEFAULT` text COLLATE utf8mb3_bin,
  `IS_NULLABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `DATA_TYPE` longtext COLLATE utf8mb3_bin,
  `CHARACTER_MAXIMUM_LENGTH` bigint,
  `CHARACTER_OCTET_LENGTH` bigint,
  `NUMERIC_PRECISION` bigint unsigned,
  `NUMERIC_SCALE` bigint unsigned,
  `DATETIME_PRECISION` int unsigned,
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `COLUMN_TYPE` mediumtext COLLATE utf8mb3_bin NOT NULL,
  `COLUMN_KEY` enum('','PRI','UNI','MUL') COLLATE utf8mb3_bin NOT NULL,
  `EXTRA` varchar(256) COLLATE utf8mb3_general_ci,
  `PRIVILEGES` varchar(154) COLLATE utf8mb3_general_ci,
  `COLUMN_COMMENT` text COLLATE utf8mb3_bin NOT NULL,
  `GENERATION_EXPRESSION` longtext COLLATE utf8mb3_bin NOT NULL,
  `SRS_ID` int unsigned
);
CREATE TABLE STATISTICS (
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `NON_UNIQUE` int NOT NULL,
  `INDEX_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `INDEX_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `SEQ_IN_INDEX` int unsigned NOT NULL,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `COLLATION` varchar(1) COLLATE utf8mb3_general_ci,
  `CARDINALITY` bigint,
  `SUB_PART` bigint,
  `PACKED` varbinary(0),
  `NULLABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `INDEX_TYPE` varchar(11) COLLATE utf8mb3_bin NOT NULL,
  `COMMENT` varchar(8) COLLATE utf8mb3_general_ci NOT NULL,
  `INDEX_COMMENT` varchar(2048) COLLATE utf8mb3_bin NOT NULL,
  `IS_VISIBLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `EXPRESSION` longtext COLLATE utf8mb3_bin
);
CREATE TABLE KEY_COLUMN_USAGE (
  `CONSTRAINT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `ORDINAL_POSITION` int unsigned NOT NULL,
  `POSITION_IN_UNIQUE_CONSTRAINT` int unsigned,
  `REFERENCED_TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin,
  `REFERENCED_TABLE_NAME` varchar(64) COLLATE utf8mb3_bin,
  `REFERENCED_COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci
);
CREATE TABLE KEYWORDS (
  `WORD` varchar(128) DEFAULT NULL,
  `RESERVED` int DEFAULT NULL
);
CREATE TABLE TABLE_CONSTRAINTS (
  `CONSTRAINT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_TYPE` varchar(11) COLLATE utf8mb3_bin NOT NULL,
  `ENFORCED` varchar(3) COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE REFERENTIAL_CONSTRAINTS (
  `CONSTRAINT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `UNIQUE_CONSTRAINT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `UNIQUE_CONSTRAINT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `UNIQUE_CONSTRAINT_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `MATCH_OPTION` enum('NONE','PARTIAL','FULL') COLLATE utf8mb3_bin NOT NULL,
  `UPDATE_RULE` enum('NO ACTION','RESTRICT','CASCADE','SET NULL','SET DEFAULT') COLLATE utf8mb3_bin NOT NULL,
  `DELETE_RULE` enum('NO ACTION','RESTRICT','CASCADE','SET NULL','SET DEFAULT') COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `REFERENCED_TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE CHECK_CONSTRAINTS (
  `CONSTRAINT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `CONSTRAINT_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `CHECK_CLAUSE` longtext COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE VIEWS (
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `VIEW_DEFINITION` longtext COLLATE utf8mb3_bin,
  `CHECK_OPTION` enum('NONE','LOCAL','CASCADED') COLLATE utf8mb3_bin,
  `IS_UPDATABLE` enum('NO','YES') COLLATE utf8mb3_bin,
  `DEFINER` varchar(288) COLLATE utf8mb3_bin,
  `SECURITY_TYPE` varchar(7) COLLATE utf8mb3_bin,
  `CHARACTER_SET_CLIENT` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `COLLATION_CONNECTION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ROUTINES (
  `SPECIFIC_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `ROUTINE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `ROUTINE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `ROUTINE_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `ROUTINE_TYPE` enum('FUNCTION','PROCEDURE') COLLATE utf8mb3_bin NOT NULL,
  `DATA_TYPE` longtext COLLATE utf8mb3_bin,
  `CHARACTER_MAXIMUM_LENGTH` bigint,
  `CHARACTER_OCTET_LENGTH` bigint,
  `NUMERIC_PRECISION` int unsigned,
  `NUMERIC_SCALE` int unsigned,
  `DATETIME_PRECISION` int unsigned,
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `DTD_IDENTIFIER` longtext COLLATE utf8mb3_bin,
  `ROUTINE_BODY` varchar(8) COLLATE utf8mb3_general_ci NOT NULL,
  `ROUTINE_DEFINITION` longtext COLLATE utf8mb3_bin,
  `EXTERNAL_NAME` varbinary(0),
  `EXTERNAL_LANGUAGE` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `PARAMETER_STYLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_DETERMINISTIC` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `SQL_DATA_ACCESS` enum('CONTAINS SQL','NO SQL','READS SQL DATA','MODIFIES SQL DATA') COLLATE utf8mb3_bin NOT NULL,
  `SQL_PATH` varbinary(0),
  `SECURITY_TYPE` enum('DEFAULT','INVOKER','DEFINER') COLLATE utf8mb3_bin NOT NULL,
  `CREATED` timestamp NOT NULL,
  `LAST_ALTERED` timestamp NOT NULL,
  `SQL_MODE` set('REAL_AS_FLOAT','PIPES_AS_CONCAT','ANSI_QUOTES','IGNORE_SPACE','NOT_USED','ONLY_FULL_GROUP_BY','NO_UNSIGNED_SUBTRACTION','NO_DIR_IN_CREATE','NOT_USED_9','NOT_USED_10','NOT_USED_11','NOT_USED_12','NOT_USED_13','NOT_USED_14','NOT_USED_15','NOT_USED_16','NOT_USED_17','NOT_USED_18','ANSI','NO_AUTO_VALUE_ON_ZERO','NO_BACKSLASH_ESCAPES','STRICT_TRANS_TABLES','STRICT_ALL_TABLES','NO_ZERO_IN_DATE','NO_ZERO_DATE','ALLOW_INVALID_DATES','ERROR_FOR_DIVISION_BY_ZERO','TRADITIONAL','NOT_USED_29','HIGH_NOT_PRECEDENCE','NO_ENGINE_SUBSTITUTION','PAD_CHAR_TO_FULL_LENGTH','TIME_TRUNCATE_FRACTIONAL') COLLATE utf8mb3_bin NOT NULL,
  `ROUTINE_COMMENT` text COLLATE utf8mb3_bin NOT NULL,
  `DEFINER` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `CHARACTER_SET_CLIENT` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `COLLATION_CONNECTION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DATABASE_COLLATION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE PARAMETERS (
  `SPECIFIC_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `SPECIFIC_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `SPECIFIC_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `ORDINAL_POSITION` bigint unsigned NOT NULL,
  `PARAMETER_MODE` varchar(5) COLLATE utf8mb3_bin,
  `PARAMETER_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `DATA_TYPE` longtext COLLATE utf8mb3_bin,
  `CHARACTER_MAXIMUM_LENGTH` bigint,
  `CHARACTER_OCTET_LENGTH` bigint,
  `NUMERIC_PRECISION` int unsigned,
  `NUMERIC_SCALE` bigint,
  `DATETIME_PRECISION` int unsigned,
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `DTD_IDENTIFIER` mediumtext COLLATE utf8mb3_bin NOT NULL,
  `ROUTINE_TYPE` enum('FUNCTION','PROCEDURE') COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE TRIGGERS (
  `TRIGGER_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TRIGGER_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TRIGGER_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `EVENT_MANIPULATION` enum('INSERT','UPDATE','DELETE') COLLATE utf8mb3_bin NOT NULL,
  `EVENT_OBJECT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `EVENT_OBJECT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `EVENT_OBJECT_TABLE` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `ACTION_ORDER` int unsigned NOT NULL,
  `ACTION_CONDITION` varbinary(0),
  `ACTION_STATEMENT` longtext COLLATE utf8mb3_bin NOT NULL,
  `ACTION_ORIENTATION` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `ACTION_TIMING` enum('BEFORE','AFTER') COLLATE utf8mb3_bin NOT NULL,
  `ACTION_REFERENCE_OLD_TABLE` varbinary(0),
  `ACTION_REFERENCE_NEW_TABLE` varbinary(0),
  `ACTION_REFERENCE_OLD_ROW` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `ACTION_REFERENCE_NEW_ROW` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `CREATED` timestamp(2) NOT NULL,
  `SQL_MODE` set('REAL_AS_FLOAT','PIPES_AS_CONCAT','ANSI_QUOTES','IGNORE_SPACE','NOT_USED','ONLY_FULL_GROUP_BY','NO_UNSIGNED_SUBTRACTION','NO_DIR_IN_CREATE','NOT_USED_9','NOT_USED_10','NOT_USED_11','NOT_USED_12','NOT_USED_13','NOT_USED_14','NOT_USED_15','NOT_USED_16','NOT_USED_17','NOT_USED_18','ANSI','NO_AUTO_VALUE_ON_ZERO','NO_BACKSLASH_ESCAPES','STRICT_TRANS_TABLES','STRICT_ALL_TABLES','NO_ZERO_IN_DATE','NO_ZERO_DATE','ALLOW_INVALID_DATES','ERROR_FOR_DIVISION_BY_ZERO','TRADITIONAL','NOT_USED_29','HIGH_NOT_PRECEDENCE','NO_ENGINE_SUBSTITUTION','PAD_CHAR_TO_FULL_LENGTH','TIME_TRUNCATE_FRACTIONAL') COLLATE utf8mb3_bin NOT NULL,
  `DEFINER` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `CHARACTER_SET_CLIENT` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `COLLATION_CONNECTION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DATABASE_COLLATION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE EVENTS (
  `EVENT_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `EVENT_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `EVENT_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DEFINER` varchar(288) COLLATE utf8mb3_bin NOT NULL,
  `TIME_ZONE` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `EVENT_BODY` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `EVENT_DEFINITION` longtext COLLATE utf8mb3_bin NOT NULL,
  `EVENT_TYPE` varchar(9) COLLATE utf8mb3_general_ci NOT NULL,
  `EXECUTE_AT` datetime,
  `INTERVAL_VALUE` varchar(256) COLLATE utf8mb3_general_ci,
  `INTERVAL_FIELD` enum('YEAR','QUARTER','MONTH','DAY','HOUR','MINUTE','WEEK','SECOND','MICROSECOND','YEAR_MONTH','DAY_HOUR','DAY_MINUTE','DAY_SECOND','HOUR_MINUTE','HOUR_SECOND','MINUTE_SECOND','DAY_MICROSECOND','HOUR_MICROSECOND','MINUTE_MICROSECOND','SECOND_MICROSECOND') COLLATE utf8mb3_bin,
  `SQL_MODE` set('REAL_AS_FLOAT','PIPES_AS_CONCAT','ANSI_QUOTES','IGNORE_SPACE','NOT_USED','ONLY_FULL_GROUP_BY','NO_UNSIGNED_SUBTRACTION','NO_DIR_IN_CREATE','NOT_USED_9','NOT_USED_10','NOT_USED_11','NOT_USED_12','NOT_USED_13','NOT_USED_14','NOT_USED_15','NOT_USED_16','NOT_USED_17','NOT_USED_18','ANSI','NO_AUTO_VALUE_ON_ZERO','NO_BACKSLASH_ESCAPES','STRICT_TRANS_TABLES','STRICT_ALL_TABLES','NO_ZERO_IN_DATE','NO_ZERO_DATE','ALLOW_INVALID_DATES','ERROR_FOR_DIVISION_BY_ZERO','TRADITIONAL','NOT_USED_29','HIGH_NOT_PRECEDENCE','NO_ENGINE_SUBSTITUTION','PAD_CHAR_TO_FULL_LENGTH','TIME_TRUNCATE_FRACTIONAL') COLLATE utf8mb3_bin NOT NULL,
  `STARTS` datetime,
  `ENDS` datetime,
  `STATUS` varchar(21) COLLATE utf8mb3_bin NOT NULL,
  `ON_COMPLETION` varchar(12) COLLATE utf8mb3_general_ci NOT NULL,
  `CREATED` timestamp NOT NULL,
  `LAST_ALTERED` timestamp NOT NULL,
  `LAST_EXECUTED` datetime,
  `EVENT_COMMENT` varchar(2048) COLLATE utf8mb3_bin NOT NULL,
  `ORIGINATOR` int unsigned NOT NULL,
  `CHARACTER_SET_CLIENT` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `COLLATION_CONNECTION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DATABASE_COLLATION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE PARTITIONS (
  `TABLE_CATALOG` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `PARTITION_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `SUBPARTITION_NAME` varchar(64) COLLATE utf8mb3_general_ci,
  `PARTITION_ORDINAL_POSITION` int unsigned,
  `SUBPARTITION_ORDINAL_POSITION` int unsigned,
  `PARTITION_METHOD` varchar(13) COLLATE utf8mb3_general_ci,
  `SUBPARTITION_METHOD` varchar(13) COLLATE utf8mb3_general_ci,
  `PARTITION_EXPRESSION` varchar(2048) COLLATE utf8mb3_bin,
  `SUBPARTITION_EXPRESSION` varchar(2048) COLLATE utf8mb3_bin,
  `PARTITION_DESCRIPTION` text COLLATE utf8mb3_bin,
  `TABLE_ROWS` bigint unsigned,
  `AVG_ROW_LENGTH` bigint unsigned,
  `DATA_LENGTH` bigint unsigned,
  `MAX_DATA_LENGTH` bigint unsigned,
  `INDEX_LENGTH` bigint unsigned,
  `DATA_FREE` bigint unsigned,
  `CREATE_TIME` timestamp NOT NULL,
  `UPDATE_TIME` datetime,
  `CHECK_TIME` datetime,
  `CHECKSUM` bigint,
  `PARTITION_COMMENT` text COLLATE utf8mb3_bin NOT NULL,
  `NODEGROUP` varchar(256) COLLATE utf8mb3_general_ci,
  `TABLESPACE_NAME` varchar(268) COLLATE utf8mb3_bin
);
CREATE TABLE CHARACTER_SETS (
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DEFAULT_COLLATE_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `DESCRIPTION` varchar(2048) COLLATE utf8mb3_general_ci NOT NULL,
  `MAXLEN` int unsigned NOT NULL
);
CREATE TABLE COLLATIONS (
  `COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `ID` bigint unsigned NOT NULL,
  `IS_DEFAULT` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_COMPILED` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `SORTLEN` int unsigned NOT NULL,
  `PAD_ATTRIBUTE` enum('PAD SPACE','NO PAD') COLLATE utf8mb3_bin NOT NULL
);
CREATE TABLE COLLATION_CHARACTER_SET_APPLICABILITY (
  `COLLATION_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `CHARACTER_SET_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ENGINES (
  `ENGINE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `SUPPORT` varchar(8) COLLATE utf8mb3_general_ci NOT NULL,
  `COMMENT` varchar(80) COLLATE utf8mb3_general_ci NOT NULL,
  `TRANSACTIONS` varchar(3) COLLATE utf8mb3_general_ci,
  `XA` varchar(3) COLLATE utf8mb3_general_ci,
  `SAVEPOINTS` varchar(3) COLLATE utf8mb3_general_ci
);
CREATE TABLE PLUGINS (
  `PLUGIN_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PLUGIN_VERSION` varchar(20) COLLATE utf8mb3_general_ci NOT NULL,
  `PLUGIN_STATUS` varchar(10) COLLATE utf8mb3_general_ci NOT NULL,
  `PLUGIN_TYPE` varchar(80) COLLATE utf8mb3_general_ci NOT NULL,
  `PLUGIN_TYPE_VERSION` varchar(20) COLLATE utf8mb3_general_ci NOT NULL,
  `PLUGIN_LIBRARY` varchar(64) COLLATE utf8mb3_general_ci,
  `PLUGIN_LIBRARY_VERSION` varchar(20) COLLATE utf8mb3_general_ci,
  `PLUGIN_AUTHOR` varchar(64) COLLATE utf8mb3_general_ci,
  `PLUGIN_DESCRIPTION` longtext COLLATE utf8mb3_general_ci,
  `PLUGIN_LICENSE` varchar(80) COLLATE utf8mb3_general_ci,
  `LOAD_OPTION` varchar(64) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE PROCESSLIST (
  `ID` bigint unsigned NOT NULL,
  `USER` varchar(32) COLLATE utf8mb3_general_ci NOT NULL,
  `HOST` varchar(261) COLLATE utf8mb3_general_ci NOT NULL,
  `DB` varchar(64) COLLATE utf8mb3_general_ci,
  `COMMAND` varchar(16) COLLATE utf8mb3_general_ci NOT NULL,
  `TIME` int NOT NULL,
  `STATE` varchar(64) COLLATE utf8mb3_general_ci,
  `INFO` longtext COLLATE utf8mb3_general_ci
);
CREATE TABLE FILES (
  `FILE_ID` bigint,
  `FILE_NAME` text COLLATE utf8mb3_bin,
  `FILE_TYPE` varchar(256) COLLATE utf8mb3_general_ci,
  `TABLESPACE_NAME` varchar(268) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_CATALOG` varchar(0) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` varbinary(0),
  `TABLE_NAME` varbinary(0),
  `LOGFILE_GROUP_NAME` varchar(256) COLLATE utf8mb3_general_ci,
  `LOGFILE_GROUP_NUMBER` bigint,
  `ENGINE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `FULLTEXT_KEYS` varbinary(0),
  `DELETED_ROWS` varbinary(0),
  `UPDATE_COUNT` varbinary(0),
  `FREE_EXTENTS` bigint,
  `TOTAL_EXTENTS` bigint,
  `EXTENT_SIZE` bigint,
  `INITIAL_SIZE` bigint,
  `MAXIMUM_SIZE` bigint,
  `AUTOEXTEND_SIZE` bigint,
  `CREATION_TIME` varbinary(0),
  `LAST_UPDATE_TIME` varbinary(0),
  `LAST_ACCESS_TIME` varbinary(0),
  `RECOVER_TIME` varbinary(0),
  `TRANSACTION_COUNTER` varbinary(0),
  `VERSION` bigint,
  `ROW_FORMAT` varchar(256) COLLATE utf8mb3_general_ci,
  `TABLE_ROWS` varbinary(0),
  `AVG_ROW_LENGTH` varbinary(0),
  `DATA_LENGTH` varbinary(0),
  `MAX_DATA_LENGTH` varbinary(0),
  `INDEX_LENGTH` varbinary(0),
  `DATA_FREE` bigint,
  `CREATE_TIME` varbinary(0),
  `UPDATE_TIME` varbinary(0),
  `CHECK_TIME` varbinary(0),
  `CHECKSUM` varbinary(0),
  `STATUS` varchar(256) COLLATE utf8mb3_general_ci,
  `EXTRA` varchar(256) COLLATE utf8mb3_general_ci
);
CREATE TABLE COLUMN_STATISTICS (
  `SCHEMA_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_bin NOT NULL,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `HISTOGRAM` json NOT NULL
);
CREATE TABLE USER_PRIVILEGES (
  `GRANTEE` varchar(292) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(512) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE SCHEMA_PRIVILEGES (
  `GRANTEE` varchar(292) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(512) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE TABLE_PRIVILEGES (
  `GRANTEE` varchar(292) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(512) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE COLUMN_PRIVILEGES (
  `GRANTEE` varchar(292) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(512) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `COLUMN_NAME` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` varchar(64) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE USER_ATTRIBUTES (
  `USER` char(32) COLLATE utf8mb3_bin NOT NULL,
  `HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `ATTRIBUTE` longtext COLLATE utf8mb4_bin
);
CREATE TABLE APPLICABLE_ROLES (
  `USER` varchar(97) COLLATE utf8mb3_general_ci,
  `HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `GRANTEE` varchar(97) COLLATE utf8mb3_general_ci,
  `GRANTEE_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `ROLE_NAME` varchar(255) COLLATE utf8mb3_general_ci,
  `ROLE_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_DEFAULT` varchar(3) COLLATE utf8mb3_general_ci,
  `IS_MANDATORY` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ADMINISTRABLE_ROLE_AUTHORIZATIONS (
  `USER` varchar(97) COLLATE utf8mb3_general_ci,
  `HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `GRANTEE` varchar(97) COLLATE utf8mb3_general_ci,
  `GRANTEE_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `ROLE_NAME` varchar(255) COLLATE utf8mb3_general_ci,
  `ROLE_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `IS_DEFAULT` varchar(3) COLLATE utf8mb3_general_ci,
  `IS_MANDATORY` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ENABLED_ROLES (
  `ROLE_NAME` varchar(255) COLLATE utf8mb3_general_ci,
  `ROLE_HOST` varchar(255) COLLATE utf8mb3_general_ci,
  `IS_DEFAULT` varchar(3) COLLATE utf8mb3_general_ci,
  `IS_MANDATORY` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ROLE_TABLE_GRANTS (
  `GRANTOR` varchar(97) COLLATE utf8mb3_general_ci,
  `GRANTOR_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `GRANTEE` char(32) COLLATE utf8mb3_bin NOT NULL,
  `GRANTEE_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` char(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` char(64) COLLATE utf8mb3_bin NOT NULL,
  `PRIVILEGE_TYPE` set('Select','Insert','Update','Delete','Create','Drop','Grant','References','Index','Alter','Create View','Show view','Trigger') COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ROLE_COLUMN_GRANTS (
  `GRANTOR` varchar(97) COLLATE utf8mb3_general_ci,
  `GRANTOR_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `GRANTEE` char(32) COLLATE utf8mb3_bin NOT NULL,
  `GRANTEE_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `TABLE_CATALOG` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `TABLE_SCHEMA` char(64) COLLATE utf8mb3_bin NOT NULL,
  `TABLE_NAME` char(64) COLLATE utf8mb3_bin NOT NULL,
  `COLUMN_NAME` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` set('Select','Insert','Update','References') COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE ROLE_ROUTINE_GRANTS (
  `GRANTOR` varchar(97) COLLATE utf8mb3_general_ci,
  `GRANTOR_HOST` varchar(256) COLLATE utf8mb3_general_ci,
  `GRANTEE` char(32) COLLATE utf8mb3_bin NOT NULL,
  `GRANTEE_HOST` char(255) COLLATE ascii_general_ci NOT NULL,
  `SPECIFIC_CATALOG` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `SPECIFIC_SCHEMA` char(64) COLLATE utf8mb3_bin NOT NULL,
  `SPECIFIC_NAME` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `ROUTINE_CATALOG` varchar(3) COLLATE utf8mb3_general_ci NOT NULL,
  `ROUTINE_SCHEMA` char(64) COLLATE utf8mb3_bin NOT NULL,
  `ROUTINE_NAME` char(64) COLLATE utf8mb3_general_ci NOT NULL,
  `PRIVILEGE_TYPE` set('Execute','Alter Routine','Grant') COLLATE utf8mb3_general_ci NOT NULL,
  `IS_GRANTABLE` varchar(3) COLLATE utf8mb3_general_ci NOT NULL
);
CREATE TABLE INNODB_FT_DEFAULT_STOPWORD (
  `value` varchar(18) COLLATE utf8mb3_general_ci NOT NULL
);
