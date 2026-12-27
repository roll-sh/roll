// MySQL Connector/J: metadata calls, server prepared statements, cursor fetch, batches, generated keys.
import java.sql.*; import java.util.*;
public class Jdbc {
  static void show(String n, Object v) { System.out.println(n + " " + v); }
  interface Do { void run() throws Exception; }
  static void err(String n, Do f) { try { f.run(); show(n, "no error"); } catch (SQLException e) { show(n, e.getClass().getSimpleName() + " " + e.getErrorCode() + " " + e.getSQLState() + " " + e.getMessage().lines().findFirst().orElse("")); } catch (Exception e) { show(n, e.toString()); } }
  static void rows(String n, ResultSet r, boolean types) throws SQLException { ResultSetMetaData m = r.getMetaData(); if (types) for (int i = 1; i <= m.getColumnCount(); i++) show(n + " column", m.getColumnLabel(i) + " " + m.getColumnTypeName(i) + " " + m.getColumnType(i) + " " + m.getPrecision(i) + " " + m.getScale(i) + " " + m.isNullable(i) + " " + m.isAutoIncrement(i) + " " + m.getTableName(i));
    while (r.next()) { StringBuilder b = new StringBuilder(); for (int i = 1; i <= m.getColumnCount(); i++) { Object o = m.getColumnType(i) == Types.TIME ? r.getString(i) : r.getObject(i); b.append(o instanceof byte[] x ? HexFormat.of().formatHex(x) : o).append(" | "); } show(n, b); } }
  public static void main(String[] a) throws Exception {
    String base = "jdbc:mysql://" + a[0] + ":" + a[1] + "/" + a[2] + "?allowPublicKeyRetrieval=true&connectionTimeZone=UTC&forceConnectionTimeZoneToSession=true";
    err("wrong password", () -> DriverManager.getConnection(base, "driver", "no"));
    for (String o : new String[] {"&sslMode=DISABLED", "&useServerPrepStmts=true&useCursorFetch=true&cachePrepStmts=true", "&rewriteBatchedStatements=true&useCompression=true"}) try (Connection c = DriverManager.getConnection(base + o, "driver", "p@ss:w/ord")) {
      show("== options", o); show("server", c.getMetaData().getDatabaseProductVersion() + " " + c.getTransactionIsolation() + " " + c.getCatalog() + " " + c.isValid(2));
      try (Statement s = c.createStatement()) { rows("types", s.executeQuery("SELECT * FROM types WHERE id <> 3 ORDER BY id"), true); }
      try (PreparedStatement p = c.prepareStatement("SELECT id, vc, ? AS x FROM types WHERE id <= ? ORDER BY id")) { p.setFetchSize(1); p.setString(1, "é"); p.setInt(2, 3); rows("prepared", p.executeQuery(), false); p.setNull(1, Types.VARCHAR); p.setInt(2, 1); rows("again", p.executeQuery(), false); }
      c.setAutoCommit(false); try (PreparedStatement p = c.prepareStatement("INSERT INTO types (vc) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) { for (int i = 0; i < 3; i++) { p.setString(1, "j" + i); p.addBatch(); } show("batch", Arrays.toString(p.executeBatch())); int n = 0; ResultSet k = p.getGeneratedKeys(); while (k.next()) n++; show("keys", n); }
      err("duplicate", () -> c.createStatement().execute("INSERT INTO types (vc) VALUES ('j0')")); Savepoint sp = c.setSavepoint("sp"); c.createStatement().executeUpdate("DELETE FROM types WHERE vc LIKE 'j%'"); c.rollback(sp); rows("saved", c.createStatement().executeQuery("SELECT COUNT(*) FROM types WHERE vc LIKE 'j%'"), false); c.rollback(); c.setAutoCommit(true);
      err("timeout", () -> { Statement s = c.createStatement(); s.setQueryTimeout(1); s.execute("SELECT SLEEP(4)"); }); c.setReadOnly(true); err("read only", () -> c.createStatement().execute("DELETE FROM types")); c.setReadOnly(false); c.setTransactionIsolation(Connection.TRANSACTION_SERIALIZABLE); show("isolation", c.getTransactionIsolation());
      DatabaseMetaData d = c.getMetaData(); rows("tables", d.getTables(a[2], null, "%", null), false); rows("columns", d.getColumns(a[2], null, "types", "%"), false); rows("keys", d.getPrimaryKeys(a[2], null, "types"), false); rows("indexes", d.getIndexInfo(a[2], null, "types", false, true), false); rows("foreign", d.getImportedKeys(a[2], null, "many"), false); rows("procedures", d.getProcedures(a[2], null, "%"), false); rows("typeinfo", d.getTypeInfo(), false);
      try (CallableStatement k = c.prepareCall("{? = call LENGTH(?)}")) { show("callable", "ok"); } catch (SQLException e) { show("callable", e.getErrorCode()); } }
  }
}
