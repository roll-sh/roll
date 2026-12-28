import jakarta.persistence.*;
import java.math.*; import java.time.*; import java.util.*; import java.util.function.*;
import jakarta.persistence.CascadeType; import jakarta.persistence.OrderBy; import jakarta.persistence.Version;
import org.hibernate.*; import org.hibernate.annotations.*; import org.hibernate.annotations.BatchSize; import org.hibernate.cfg.Configuration; import org.hibernate.type.SqlTypes;

/** Hibernate as applications use it: its schema made, checked and changed; entities, associations, HQL, locks, batches.
 *  Once with Connector/J's statements as texts, once prepared on the server. */
public class App {
  public enum Kind { NEW, PAID, SENT }
  @Embeddable public static class Address { public String city; @Column(length = 10) public String zip; }
  @MappedSuperclass public static abstract class Base { @Id @GeneratedValue(strategy = GenerationType.IDENTITY) public Long id; @Version public int version; @CreationTimestamp public Instant made; @UpdateTimestamp public LocalDateTime changed; }
  @Entity(name = "Customer") @Table(name = "customers", indexes = @Index(columnList = "name, city"), uniqueConstraints = @UniqueConstraint(columnNames = "email"))
  public static class Customer extends Base { @Column(nullable = false, length = 80) public String name; public String email; @Embedded public Address address = new Address(); public LocalDate born; public Boolean active = true;
    @OneToMany(mappedBy = "customer", cascade = CascadeType.ALL, orphanRemoval = true) @OrderBy("id") public List<Order> orders = new ArrayList<>(); @ElementCollection public Set<String> tags = new HashSet<>(); @JdbcTypeCode(SqlTypes.JSON) public Map<String, Object> extra; }
  @Entity(name = "Order") @Table(name = "orders") public static class Order extends Base { @ManyToOne(fetch = FetchType.LAZY, optional = false) public Customer customer; @Enumerated(EnumType.STRING) public Kind kind = Kind.NEW; @Enumerated(EnumType.ORDINAL) public Kind other = Kind.PAID; @Column(precision = 12, scale = 2) public BigDecimal total = BigDecimal.ZERO; public OffsetDateTime at; public Duration took;
    @OneToMany(mappedBy = "order", cascade = CascadeType.ALL, orphanRemoval = true) public List<Line> lines = new ArrayList<>(); @Formula("(select count(*) from order_lines l where l.order_id = id)") public int count; }
  @Entity(name = "Line") @Table(name = "order_lines") @BatchSize(size = 5) public static class Line { @EmbeddedId public LineId id = new LineId(); @MapsId("orderId") @ManyToOne public Order order; @MapsId("productId") @ManyToOne public Product product; public int quantity; public double weight; }
  @Embeddable public static class LineId implements java.io.Serializable { @Column(name = "order_id") public Long orderId; @Column(name = "product_id") public UUID productId; public boolean equals(Object o) { return o instanceof LineId l && Objects.equals(l.orderId, orderId) && Objects.equals(l.productId, productId); } public int hashCode() { return Objects.hash(orderId, productId); } }
  @Entity(name = "Product") @Inheritance(strategy = InheritanceType.JOINED) @SQLRestriction("gone = false") public static class Product { @Id public UUID id; public String title; @Column(precision = 10, scale = 4) public BigDecimal price; public boolean gone; @Lob public String text; @Lob public byte[] raw; @ManyToMany public Set<Category> categories = new HashSet<>(); }
  @Entity(name = "Book") public static class Book extends Product { public String isbn; public Year year; }
  @Entity(name = "Food") public static class Food extends Product { public LocalTime opens; public Float kcal; }
  @Entity(name = "Category") @Inheritance(strategy = InheritanceType.SINGLE_TABLE) @DiscriminatorColumn(name = "sort", length = 8) public static class Category { @Id @GeneratedValue(strategy = GenerationType.TABLE) public Integer id; @NaturalId public String code; @ManyToOne(fetch = FetchType.LAZY) public Category up; }
  @Entity(name = "Special") public static class Special extends Category { public String why; }
  @Entity(name = "Job") public static class Job { @Id @GeneratedValue(strategy = GenerationType.SEQUENCE) public Long id; public String state; public short prio; public char mark = 'x'; public byte small; public ZonedDateTime due; }
  public record Sum(String name, Long orders, BigDecimal total) {}

  static SessionFactory open(String url, String schema) {
    Configuration c = new Configuration(); for (Class<?> k : List.of(Customer.class, Order.class, Line.class, Product.class, Book.class, Food.class, Category.class, Special.class, Job.class)) c.addAnnotatedClass(k);
    c.setProperty("hibernate.connection.url", url).setProperty("hibernate.connection.username", "hibernate").setProperty("hibernate.connection.password", "app-pw").setProperty("hibernate.hbm2ddl.auto", schema).setProperty("hibernate.hbm2ddl.halt_on_error", "true").setProperty("hibernate.jdbc.batch_size", "10").setProperty("hibernate.order_inserts", "true").setProperty("hibernate.connection.pool_size", "3").setProperty("hibernate.jdbc.time_zone", "UTC");
    return c.buildSessionFactory();
  }
  static void ask(String what, Runnable r) { try { r.run(); } catch (RuntimeException e) { Throwable t = e; while (t.getCause() != null) t = t.getCause(); System.out.println("ERROR " + (t instanceof java.sql.SQLException s ? s.getErrorCode() + " " : "0000 ") + what + ": " + t.getMessage()); } }
  static void refused(String what, int code, Runnable r) { try { r.run(); System.out.println("ERROR 0000 " + what + " was not refused"); } catch (RuntimeException e) { Throwable t = e; while (t.getCause() != null) t = t.getCause(); int is = t instanceof java.sql.SQLException s ? s.getErrorCode() : 0; if (is != code) System.out.println("ERROR 0000 " + what + ": " + is + " " + t.getMessage()); } }

  static void use(SessionFactory f, String n) {
    UUID b = new UUID(1, n.length()), o = new UUID(2, n.length()); Long[] id = new Long[2];
    ask("persist", () -> f.inTransaction(s -> {
      Category all = new Category(); all.code = "all" + n; s.persist(all); Special sp = new Special(); sp.code = "sp" + n; sp.up = all; sp.why = "é"; s.persist(sp);
      Book k = new Book(); k.id = b; k.title = "It's"; k.price = new BigDecimal("12.5"); k.isbn = "978"; k.year = Year.of(2024); k.text = "long ".repeat(9); k.raw = new byte[]{0, 1, (byte) 255}; k.categories.add(all); k.categories.add(sp); s.persist(k);
      Food d = new Food(); d.id = o; d.title = "Bread"; d.price = new BigDecimal("0.3333"); d.opens = LocalTime.of(7, 30); d.kcal = 2.5f; s.persist(d);
      for (int i = 0; i < 6; i++) { Customer c = new Customer(); c.name = "C" + i; c.email = n + i + "@x.io"; c.address.city = i % 2 == 0 ? "Oslo" : "Rome"; c.address.zip = "0" + i; c.born = LocalDate.of(1990, 2, 1 + i); c.tags.addAll(List.of("a", "b" + i)); c.extra = Map.of("k", i, "l", List.of(1, "x"));
        for (int j = 0; j < i; j++) { Order r = new Order(); r.customer = c; r.kind = Kind.values()[j % 3]; r.total = new BigDecimal(j + ".25"); r.at = OffsetDateTime.of(2024, 1, 1 + j, 10, 0, 0, 0, ZoneOffset.ofHours(2)); r.took = Duration.ofSeconds(90); c.orders.add(r); Line l = new Line(); l.order = r; l.product = j % 2 == 0 ? k : d; l.quantity = j + 1; l.weight = 0.1 * j; r.lines.add(l); }
        s.persist(c); id[0] = c.id; }
      for (int i = 0; i < 25; i++) { Job j = new Job(); j.state = "new"; j.prio = (short) (i % 3); j.due = ZonedDateTime.of(2024, 1, 1, 0, 0, 0, 0, ZoneId.of("UTC")); s.persist(j); } }));
    ask("read", () -> f.inSession(s -> {
      Customer c = s.find(Customer.class, id[0]); c.orders.size(); c.tags.size(); c.orders.forEach(x -> x.lines.forEach(l -> l.product.title.length())); s.clear();
      s.find(Product.class, b).categories.size(); s.bySimpleNaturalId(Category.class).load("sp" + n); s.byMultipleIds(Customer.class).multiLoad(1L, 2L, 99L);
      s.createSelectionQuery("from Customer c join fetch c.orders where c.address.city = :c order by c.name desc, c.id", Customer.class).setParameter("c", "Rome").getResultList();
      s.createSelectionQuery("from Customer c left join fetch c.tags where c.active = true", Customer.class).setMaxResults(2).getResultList();
      s.createSelectionQuery("from Order where kind in (:k) and total between :a and :b", Order.class).setParameterList("k", List.of(Kind.NEW, Kind.SENT)).setParameter("a", BigDecimal.ZERO).setParameter("b", new BigDecimal("3.5")).setFirstResult(1).setMaxResults(3).getResultList();
      s.createSelectionQuery("select new App$Sum(c.name, count(o), sum(o.total)) from Customer c left join c.orders o group by c.id, c.name having count(o) >= :n order by 3 desc", Sum.class).setParameter("n", 1L).getResultList();
      s.createSelectionQuery("select p.title, type(p), treat(p as Book).isbn from Product p where p.price > 0.1 and lower(p.title) like :t escape '!'", Object[].class).setParameter("t", "%b%").getResultList();
      s.createSelectionQuery("select c.name, (select max(o.total) from Order o where o.customer = c) from Customer c where exists (select 1 from Order o where o.customer = c and o.kind = App$Kind.PAID) or c.orders is empty", Object[].class).getResultList();
      s.createSelectionQuery("select year(o.at), month(o.at), cast(o.at as LocalDate), extract(hour from o.at), o.at + 1 day, coalesce(o.total, 0), o.total / 3, round(o.total, 1), concat(o.kind, '-', o.id), locate('a', 'banana', 3), substring('abcdef', 2, 3), length('é'), o.count from Order o order by o.id limit 5", Object[].class).getResultList();
      s.createSelectionQuery("select c.name, rank() over (partition by c.address.city order by c.id), sum(c.id) over (order by c.id rows between 1 preceding and current row), lag(c.name, 1) over (order by c.id) from Customer c", Object[].class).getResultList();
      s.createSelectionQuery("with sums as (select o.customer.id as who, sum(o.total) as total from Order o group by o.customer.id) select c.name, t.total from Customer c join sums t on t.who = c.id where t.total > (select avg(x.total) from sums x)", Object[].class).getResultList();
      s.createSelectionQuery("select name from Customer where id < 4 union select title from Product intersect select title from Product", String.class).getResultList();
      s.createSelectionQuery("select case when c.address.city = 'Oslo' then 1 else 2 end as g, count(distinct c.name), listagg(c.name, ',') within group (order by c.name) from Customer c group by g order by g", Object[].class).getResultList();
      s.createSelectionQuery("from Customer c where :t member of c.tags and size(c.orders) > 1 and c.born is not null", Customer.class).setParameter("t", "a").getResultCount();
      var q = f.getCriteriaBuilder().createQuery(Order.class); var r = q.from(Order.class); q.where(f.getCriteriaBuilder().and(f.getCriteriaBuilder().like(r.get("customer").get("name"), "C%"), f.getCriteriaBuilder().greaterThanOrEqualTo(r.<OffsetDateTime>get("at"), OffsetDateTime.of(2024, 1, 2, 0, 0, 0, 0, ZoneOffset.UTC)))).orderBy(f.getCriteriaBuilder().desc(r.get("id"))); s.createSelectionQuery(q).setMaxResults(4).getResultList();
      s.createNativeQuery("select id, name, ? as x from customers where id > ? order by id limit ?", Object[].class).setParameter(1, "x").setParameter(2, 1L).setParameter(3, 2).getResultList();
      try (var rows = s.createSelectionQuery("from Job order by id", Job.class).setFetchSize(10).scroll(ScrollMode.FORWARD_ONLY)) { while (rows.next()) rows.get(); } }));
    ask("change", () -> f.inTransaction(s -> {
      Customer c = s.find(Customer.class, id[0]); c.name = "New"; c.tags.remove("a"); c.tags.add("z"); c.extra = null; c.orders.remove(0); s.flush(); s.refresh(c); s.lock(c, LockModeType.PESSIMISTIC_WRITE);
      s.createMutationQuery("update Order set total = total * :f, kind = :k where total > 1").setParameter("f", new BigDecimal("1.1")).setParameter("k", Kind.PAID).executeUpdate();
      s.createMutationQuery("update versioned Customer c set c.active = false where c.id in (select o.customer.id from Order o where o.total > 3)").executeUpdate();
      s.createMutationQuery("update Book set title = upper(title), isbn = concat(isbn, :x) where price > 1").setParameter("x", "-1").executeUpdate();
      s.createMutationQuery("insert into Job (state, prio, mark, small, due) select 'copy', j.prio, j.mark, j.small, j.due from Job j where j.prio = 1").executeUpdate();
      s.createMutationQuery("insert into Category (id, code) values (900, 'v'), (901, 'w') on conflict (id) do update set code = excluded.code").executeUpdate();
      s.createMutationQuery("delete from Job where state = 'copy' and prio < 2").executeUpdate(); s.createMutationQuery("delete from Category where id >= 900").executeUpdate();
      Food m = new Food(); m.id = new UUID(9, 9); m.title = "merged"; m.price = BigDecimal.ONE; s.merge(m); s.flush(); s.remove(s.find(Food.class, m.id)); }));
    ask("queue", () -> f.inTransaction(s -> { for (Job j : s.createSelectionQuery("from Job where state = 'new' order by prio, id", Job.class).setMaxResults(3).setHibernateLockMode(LockMode.UPGRADE_SKIPLOCKED).getResultList()) j.state = "done";
      s.createSelectionQuery("from Job where id = :i", Job.class).setParameter("i", 1L).setLockMode(LockModeType.PESSIMISTIC_READ).getResultList(); s.createSelectionQuery("from Job where id = 2", Job.class).setHibernateLockMode(LockMode.UPGRADE_NOWAIT).getResultList(); }));
    ask("stateless", () -> f.inStatelessTransaction(s -> { Job j = new Job(); j.state = "s"; j.due = ZonedDateTime.of(2024, 5, 5, 5, 5, 5, 0, ZoneId.of("UTC")); s.insert(j); j.state = "t"; s.update(j); s.upsert(j); s.delete(j); }));
    ask("unlock", () -> f.inTransaction(s -> s.createMutationQuery("delete from Line where quantity > 4").executeUpdate()));
    refused("a second one of an email", 1062, () -> f.inTransaction(s -> { Customer c = new Customer(); c.name = "d"; c.email = n + "1@x.io"; s.persist(c); }));
    refused("a product in orders", 1451, () -> f.inTransaction(s -> s.createNativeMutationQuery("delete from customers where id = 2").executeUpdate()));
    try { f.inTransaction(s -> { Customer c = s.find(Customer.class, 3L); s.createNativeMutationQuery("update customers set version = version + 1 where id = 3").executeUpdate(); c.name = "late"; s.flush(); }); System.out.println("ERROR 0000 an old version was written"); } catch (OptimisticLockException e) { }
    ask("tidy", () -> f.inTransaction(s -> { Customer c = s.find(Customer.class, 4L); if (c != null) s.remove(c); s.createSelectionQuery("select count(*) from Customer", Long.class).getSingleResult(); }));
  }

  public static void main(String[] a) {
    String url = "jdbc:mysql://127.0.0.1:3307/hibernate?useSSL=false&allowPublicKeyRetrieval=true"; java.util.logging.Logger.getLogger("org.hibernate").setLevel(java.util.logging.Level.SEVERE);
    try (SessionFactory f = open(url, "create-only")) { use(f, "text"); }
    try (SessionFactory f = open(url, "validate")) { ask("validated", () -> f.inSession(s -> s.createSelectionQuery("select count(*) from Job", Long.class).getSingleResult())); }
    try (var c = java.sql.DriverManager.getConnection(url, "hibernate", "app-pw"); var s = c.createStatement()) { s.execute("ALTER TABLE customers DROP COLUMN city"); } catch (java.sql.SQLException e) { System.out.println("ERROR " + e.getErrorCode() + " " + e.getMessage()); }
    try (SessionFactory f = open(url + "&useServerPrepStmts=true&cachePrepStmts=true&rewriteBatchedStatements=true", "update")) { use(f, "server"); }
    System.out.println("OK");
  }
}
