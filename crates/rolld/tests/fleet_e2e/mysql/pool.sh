# HikariCP over Connector/J, as pool.mjs: fetches both from Maven Central, checks nothing in and runs Pool.java.
set -e
m=https://repo1.maven.org/maven2
for f in com/zaxxer/HikariCP/6.2.1/HikariCP-6.2.1.jar com/mysql/mysql-connector-j/9.1.0/mysql-connector-j-9.1.0.jar org/slf4j/slf4j-api/2.0.16/slf4j-api-2.0.16.jar; do
  curl -sSfO "$m/$f"
done
keytool -importcert -noprompt -alias fleet -file /ca.crt -keystore trust.p12 -storetype PKCS12 -storepass changeit >&2
exec java -cp "HikariCP-6.2.1.jar:mysql-connector-j-9.1.0.jar:slf4j-api-2.0.16.jar" /here/Pool.java
