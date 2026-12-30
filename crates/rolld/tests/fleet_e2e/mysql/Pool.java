import com.zaxxer.hikari.HikariConfig;
import com.zaxxer.hikari.HikariDataSource;
import java.sql.Connection;
import java.sql.SQLException;

/** HikariCP's pool against a database on the fleet, with what its own guide says to set. It does and says what pool.mjs does. */
public class Pool {
    static volatile boolean stops = false;

    public static void main(String[] args) throws Exception {
        var env = System.getenv();
        var patience = Long.parseLong(env.get("PATIENCE_MS"));
        var config = new HikariConfig();
        config.setJdbcUrl("jdbc:mysql://" + env.get("HOST") + ":3306/app?sslMode=VERIFY_IDENTITY&trustCertificateKeyStoreUrl=file:trust.p12&trustCertificateKeyStoreType=PKCS12&trustCertificateKeyStorePassword=changeit&connectTimeout=" + patience + "&socketTimeout=" + patience);
        config.setUsername(env.get("USER_NAME"));
        config.setPassword(env.get("PASSWORD"));
        config.setMaximumPoolSize(5);
        config.setConnectionTimeout(patience);
        config.setInitializationFailTimeout(-1);
        config.setAutoCommit(false);
        var main = Thread.currentThread();
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            stops = true;
            try {
                main.join(25_000);
            } catch (InterruptedException e) {
            }
        }));
        try (var pool = new HikariDataSource(config)) {
            for (long n = 1; !stops; n++) {
                long began = System.currentTimeMillis();
                boolean unclear = false, confirmed = false;
                while (!confirmed && System.currentTimeMillis() - began < 90_000) {
                    boolean commits = false;
                    try (Connection c = pool.getConnection()) {
                        for (var t : new String[] {"a", "b"}) {
                            try (var s = c.prepareStatement("INSERT INTO " + t + " VALUES (?, ?)")) {
                                s.setLong(1, n);
                                s.setString(2, "row " + n);
                                s.executeUpdate();
                            }
                        }
                        commits = true;
                        c.commit();
                        confirmed = true;
                    } catch (SQLException e) {
                        if (e.getErrorCode() == 1062) {
                            if (!unclear) System.out.println("problem row " + n + " is there, though every error so far came before its COMMIT");
                            confirmed = true;
                        } else {
                            unclear |= commits;
                            System.out.println("error " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getClass().getSimpleName());
                            Thread.sleep(250);
                        }
                    }
                }
                System.out.println(confirmed ? "ack " + n + " " + (System.currentTimeMillis() - began) : "problem row " + n + ": not confirmed for 90 s");
                Thread.sleep(25);
            }
        }
    }
}
