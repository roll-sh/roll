docker run -d --rm --name ref -e MYSQL_ALLOW_EMPTY_PASSWORD=1 mysql:8.4.13 > /dev/null
for i in $(seq 60); do docker exec ref mysql -h127.0.0.1 -uroot -e 'SELECT 1' > /dev/null 2>&1 && break; sleep 2; done
docker exec -i ref mysql -h127.0.0.1 -uroot -e "SELECT VERSION(); CREATE DATABASE test; SET GLOBAL log_bin_trust_function_creators = 1"
printf 'DELIMITER $$\nCREATE PROCEDURE q() BEGIN LOOP SET @n = 1; END LOOP; END$$\nCREATE FUNCTION f() RETURNS INT BEGIN LOOP SET @n = 1; END LOOP; RETURN 1; END$$\nCREATE PROCEDURE one() BEGIN SELECT SLEEP(3); END$$\n' | docker exec -i ref mysql -h127.0.0.1 -uroot test
for call in 'SELECT f()' 'CALL q()' 'CALL one()' 'SELECT SLEEP(3)'; do b=$(date +%s.%N); docker exec ref timeout 12 mysql -h127.0.0.1 -uroot test -e "SET max_execution_time = 1000; $call" 2>&1 | tr '\n' ' ' | sed "s/^/REF $call: /"; echo " | rc ${PIPESTATUS[0]} after $(echo "$(date +%s.%N) - $b" | bc)"; done
