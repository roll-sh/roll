CREATE USER peer IDENTIFIED BY 'x';
CREATE DATABASE other;
s2: USE other;
s2: SELECT 1;
-- volatile: ID HOST TIME
SELECT * FROM performance_schema.processlist WHERE USER = 'root' ORDER BY COMMAND;
-- volatile: ID HOST TIME
SELECT * FROM information_schema.PROCESSLIST WHERE USER = 'root' ORDER BY COMMAND;
SHOW WARNINGS;
s2 waits: SELECT SLEEP(20) /* a statement longer than a hundred characters, of which SHOW PROCESSLIST shows no more than that, unless FULL */;
-- volatile: ID HOST TIME
SELECT * FROM performance_schema.processlist WHERE INFO LIKE '%SLEEP(20)%' AND ID <> CONNECTION_ID();
KILL QUERY (SELECT ID FROM performance_schema.processlist WHERE STATE = 'User sleep');
SET @sleeper = (SELECT ID FROM performance_schema.processlist WHERE STATE = 'User sleep');
KILL QUERY @sleeper;
s2 finishes;
s2: SELECT GET_LOCK('held', 0);
s3 waits: SELECT GET_LOCK('held', 20);
-- volatile: ID HOST TIME
SELECT * FROM performance_schema.processlist WHERE STATE = 'User lock';
SET @waiter = (SELECT ID FROM performance_schema.processlist WHERE STATE = 'User lock');
KILL @waiter;
s3 finishes;
SELECT COUNT(*) FROM performance_schema.processlist WHERE ID = @waiter;
KILL 999999999;
KILL NULL;
KILL 'x';
KILL -1;
KILL QUERY 0;
KILL 1.5;
SELECT CONNECTION_ID() = (SELECT ID FROM performance_schema.processlist WHERE STATE = 'executing');
KILL CONNECTION_ID();
s4: SELECT CONNECTION_ID() > 0;
-- volatile: THREAD_ID PROCESSLIST_ID PROCESSLIST_HOST PROCESSLIST_TIME THREAD_OS_ID CONNECTION_TYPE CONTROLLED_MEMORY MAX_CONTROLLED_MEMORY TOTAL_MEMORY MAX_TOTAL_MEMORY
s4: SELECT * FROM performance_schema.threads WHERE PROCESSLIST_ID = CONNECTION_ID();
s4: SELECT PS_CURRENT_THREAD_ID() = PS_THREAD_ID(CONNECTION_ID()), PS_THREAD_ID(0);
