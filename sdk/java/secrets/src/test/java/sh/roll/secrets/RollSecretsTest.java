package sh.roll.secrets;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.charset.StandardCharsets;
import java.time.Clock;
import java.time.Duration;
import java.time.Instant;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import org.junit.jupiter.api.Test;

class RollSecretsTest {
    // A box sealed by rolld's seal_to with a fixed key, as a seal_version 2 resolve of prj_a's
    // production root for app:web is: the same vector as sdk/go/secrets and sdk/python/roll_secrets.
    static final String VECTOR_KEY = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
    static final String VECTOR_CONTEXT = "roll-secrets:v2:prj_a:production:/:app:web";
    static final Sealed VECTOR_BOX = new Sealed(1, "4VGo4G8Cos9YLaeRaeO2xuzOOYy2BYe7w9MvFEJjp3Y", "ULZjxqgWrPvCD7rT",
            "eiOEoWgfJ3dsUzohRzqbLtxVLfxr63k6nxqE-c28sVf68sWmj_IIV0rLvi8YHEM");

    // Sealed by rolld itself (crates/roll-secrets/src/crypto.rs `seal_to`, through POST …/resolve)
    // to the same key: packages/secrets/test/seal.test.ts's vector.
    static final String ROLLD_CONTEXT = "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web";
    static final Sealed ROLLD_BOX = new Sealed(1, "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU", "ksbfrm7uIhUUg1Fd",
            "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU");
    // Its seal_version 2 vector: the same values, sealed for the folder /api.
    static final Sealed ROLLD_BOX_V2 = new Sealed(1, "tlPdavb3YZY1q4NDLlEHzoaXY9yfJfyqjs_-8xU0Zlc", "pFQ_N3bty1ao5Qsw",
            "Jyma6EjgodjfWNIok_lLow6nn_Bi4GMlvkaulkA91qcagBdp_6M_yIqi_we2qtxN7Q4Psl1UY2lCe07qr8M5VXw");

    static SealKey vectorKey() {
        return SealKey.fromPrivateBytes(Base64.getUrlDecoder().decode(VECTOR_KEY));
    }

    static final String ENV = "/v1/secrets/projects/prj_a/environments/production";

    @Test
    void noAnswerIsARollSecretsExceptionNeverNamingTheToken() {
        // Nothing listens on port 1: the connection is refused at once.
        RollSecrets c = RollSecrets.builder(k -> null).api("http://127.0.0.1:1").token("rlt_fake_token").project("prj_a").retries(0).build();
        RollSecretsException e = assertThrows(RollSecretsException.class, () -> c.values("staging"));
        assertEquals(0, e.status());
        assertEquals("io", e.code());
        assertFalse(e.getMessage().contains("rlt_fake_token"));
        assertEquals("config", assertThrows(RollSecretsException.class, () -> RollSecrets.builder(k -> null).api("http://api.roll.example").token("rlt_fake").build()).code(), "plain http:// elsewhere is refused");
    }

    @Test
    void aLoginAnswered307IsAnErrorAndWhereItPointsGetsNothing() throws Exception {
        AtomicInteger reached = new AtomicInteger();
        try (FakeRolld elsewhere = new FakeRolld(r -> {
            reached.incrementAndGet();
            r.answer(200, Map.of());
        }); FakeRolld rolld = new FakeRolld(r -> {
            r.header("Location", elsewhere.url() + "/v1/secrets/login");
            r.answerText(307, "fake-s3cr3t body");
        })) {
            // A caller's client that follows redirects is used without its redirects.
            java.net.http.HttpClient follows = java.net.http.HttpClient.newBuilder().followRedirects(java.net.http.HttpClient.Redirect.ALWAYS).build();
            RollSecretsException e = assertThrows(RollSecretsException.class, () -> RollSecrets.builder(k -> null).api(rolld.url())
                    .identity("idn_fake").oidcToken(() -> "fake-oidc").httpClient(follows).build().values("staging"));
            assertEquals(307, e.status());
            assertEquals("redirect", e.code());
            assertTrue(e.getMessage().contains("never followed"), e.getMessage());
            assertFalse(e.getMessage().contains("s3cr3t"));
            assertEquals(0, reached.get(), "the OIDC token goes nowhere else");
            assertEquals(java.net.http.HttpClient.Redirect.ALWAYS, follows.followRedirects(), "the caller's client is left as it is");
        }
    }

    /** roll-seal-v2-p256: the vector @roll/secrets sealed (sdk/testdata/seal-v2-p256.json) to the P-256 key whose secret is the bytes 1..32. */
    @Test
    void aP256BoxOpensOnlyForItsContextAndKey() throws Exception {
        Map<String, Object> v = Json.object(java.nio.file.Files.readString(java.nio.file.Path.of("../../testdata/seal-v2-p256.json")));
        byte[] raw = new byte[32];
        for (int i = 0; i < 32; i++) {
            raw[i] = (byte) (i + 1);
        }
        SealKey k = SealKey.fromP256(raw, Json.str(v, "public_key"));
        assertEquals(Json.str(v, "public_key"), k.publicKey());
        Sealed box = Sealed.of(Json.obj(v, "sealed"));
        String context = RollSecrets.sealContext("prj_fzuo337olof3", "sdk-vector", "/api", "app:web");
        assertEquals("{\"DATABASE_URL\":\"postgres://app:hunter2@db/main\"}", new String(k.open(box, context), StandardCharsets.UTF_8));
        assertThrows(IllegalArgumentException.class, () -> k.open(box, RollSecrets.sealContext("prj_fzuo337olof3", "sdk-vector", "", "app:web")));
        // v is the curve: the box called v1, or an X25519 key, opens nothing.
        assertThrows(IllegalArgumentException.class, () -> k.open(new Sealed(1, box.epk(), box.nonce(), box.ct()), context));
        assertThrows(IllegalArgumentException.class, () -> vectorKey().open(box, context));
        // Another key's public key isn't this one's.
        SealKey mine = SealKey.generate(true);
        assertEquals(87, mine.publicKey().length());
        assertThrows(IllegalArgumentException.class, () -> mine.open(box, context));
        assertThrows(IllegalArgumentException.class, () -> SealKey.fromP256(raw, mine.publicKey()));
    }

    @Test
    void aBoxSealedByRollOpensOnlyForItsContext() {
        SealKey k = vectorKey();
        assertEquals("{\"DB_URL\":\"postgres://db/shop\"}", new String(k.open(VECTOR_BOX, VECTOR_CONTEXT), StandardCharsets.UTF_8));
        assertThrows(IllegalArgumentException.class, () -> k.open(VECTOR_BOX, "roll-secrets:prj_a:staging:app:web"));
        assertThrows(IllegalArgumentException.class, () -> SealKey.generate().open(VECTOR_BOX, VECTOR_CONTEXT));
        assertEquals("{\"DATABASE_URL\":\"postgres://app:hunter2@db/main\"}", new String(k.open(ROLLD_BOX, ROLLD_CONTEXT), StandardCharsets.UTF_8));
        assertThrows(IllegalArgumentException.class, () -> k.open(ROLLD_BOX, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api"));
        assertThrows(IllegalArgumentException.class, () -> SealKey.generate().open(ROLLD_BOX, ROLLD_CONTEXT));
        String v2 = RollSecrets.sealContext("prj_fzuo337olof3", "sdk-vector", "/api/", " app:web");
        assertEquals("{\"DATABASE_URL\":\"postgres://app:hunter2@db/main\"}", new String(k.open(ROLLD_BOX_V2, v2), StandardCharsets.UTF_8));
        assertThrows(IllegalArgumentException.class, () -> k.open(ROLLD_BOX_V2, RollSecrets.sealContext("prj_fzuo337olof3", "sdk-vector", "", "app:web")));
        // A version is compared whole: 4294967297 isn't 1.
        Sealed wide = Sealed.of(Map.of("v", 4294967297L, "epk", ROLLD_BOX.epk(), "nonce", ROLLD_BOX.nonce(), "ct", ROLLD_BOX.ct()));
        assertThrows(IllegalArgumentException.class, () -> k.open(wide, ROLLD_CONTEXT));
        // The public key seal_to sends, as Node's own X25519 derives it from the vector's key.
        assertEquals("B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw", k.publicKey());
    }

    /**
     * A workload identity's login, a sealed resolve, a watch whose long poll brings a change at
     * once, and a refused roll token that the client replaces with a new login.
     */
    @Test
    void aWorkloadLogsInReadsSealedValuesAndWatchesForChanges() throws Exception {
        Object lock = new Object();
        String[] state = {"d1", "one", "rlt_workload"}; // digest, value, the token that works
        AtomicInteger logins = new AtomicInteger();
        try (FakeRolld rolld = new FakeRolld(r -> {
            String auth = r.header("Authorization");
            if (r.path.equals("/v1/secrets/login")) {
                Map<String, Object> b = r.json();
                if (!"idn_ci".equals(b.get("identity")) || !"the-oidc-token".equals(b.get("token"))) {
                    r.answer(401, Map.of("error", "no identity idn_ci takes this token", "code", "unauthorized"));
                    return;
                }
                logins.incrementAndGet();
                synchronized (lock) {
                    r.answer(200, Map.of("token", state[2], "project", "prj_a", "expires_at", System.currentTimeMillis() + 3_600_000L));
                }
                return;
            }
            synchronized (lock) {
                if (!("Bearer " + state[2]).equals(auth)) {
                    r.answer(401, Map.of("error", "unauthorized"));
                    return;
                }
            }
            switch (r.path) {
                case ENV + "/digest": {
                    String since = r.query.get("since");
                    long until = System.currentTimeMillis() + 1000L * Long.parseLong(r.query.getOrDefault("wait", "0"));
                    synchronized (lock) {
                        // A long poll: held until the digest moves or the wait runs out.
                        while (since != null && since.equals(state[0]) && System.currentTimeMillis() < until) {
                            lock.wait(Math.max(1, until - System.currentTimeMillis()));
                        }
                        r.answer(200, Map.of("digest", state[0]));
                    }
                    return;
                }
                case ENV + "/values":
                    synchronized (lock) {
                        r.answer(200, FakeRolld.values(Map.of("A", state[1]), List.of()));
                    }
                    return;
                case ENV + "/resolve": {
                    Map<String, Object> b = r.json();
                    if (!"app:web".equals(b.get("consumer")) || !vectorKey().publicKey().equals(b.get("seal_to")) || !Long.valueOf(2).equals(b.get("seal_version"))) {
                        r.answer(400, Map.of("error", "bad resolve"));
                        return;
                    }
                    r.answer(200, Map.of("sealed", Map.of("v", 1, "epk", VECTOR_BOX.epk(), "nonce", VECTOR_BOX.nonce(), "ct", VECTOR_BOX.ct()),
                            "context", VECTOR_CONTEXT, "problems", List.of(), "leases", List.of(), "dynamic", List.of(), "linked", List.of("DB_URL")));
                    return;
                }
                case "/v1/secrets/projects/prj_a/environments/staging/resolve":
                    // Something in between answers staging's resolve with production's box.
                    r.answer(200, Map.of("sealed", Map.of("v", 1, "epk", VECTOR_BOX.epk(), "nonce", VECTOR_BOX.nonce(), "ct", VECTOR_BOX.ct()),
                            "context", VECTOR_CONTEXT, "problems", List.of(), "leases", List.of(), "dynamic", List.of(), "linked", List.of()));
                    return;
                default:
                    r.answer(404, Map.of("error", "not found"));
            }
        })) {
            Map<String, String> env = new java.util.HashMap<>(Map.of("ROLL_API_URL", rolld.url(), "ROLL_IDENTITY", "idn_ci", "ROLL_OIDC_TOKEN", "wrong"));
            RollSecretsException refused = assertThrows(RollSecretsException.class,
                    () -> RollSecrets.builder(env::get).build().values("production"));
            assertEquals(401, refused.status());
            assertEquals("unauthorized", refused.code());

            env.put("ROLL_OIDC_TOKEN", "the-oidc-token");
            RollSecrets c = RollSecrets.builder(env::get).build();
            Values sealed = c.resolveSealed("production", "", "app:web", vectorKey());
            assertEquals("postgres://db/shop", sealed.get("DB_URL"));
            assertEquals(List.of("DB_URL"), sealed.linked());
            RollSecretsException other = assertThrows(RollSecretsException.class, () -> c.resolveSealed("staging", "", "app:web", vectorKey()));
            assertEquals("sealed_context", other.code(), "production's box opened as staging");

            BlockingQueue<String> seen = new LinkedBlockingQueue<>();
            List<RuntimeException> errors = new ArrayList<>();
            // `every` is long: only the long poll can bring a change in time.
            try (Watch w = c.watch("production", WatchOptions.of(v -> seen.add(v.get("A"))).every(Duration.ofSeconds(30)).onError(errors::add))) {
                assertEquals("one", seen.poll(5, TimeUnit.SECONDS));
                Thread.sleep(100); // the long poll is held now
                long changed = System.nanoTime();
                synchronized (lock) {
                    state[0] = "d2";
                    state[1] = "two";
                    lock.notifyAll();
                }
                assertEquals("two", seen.poll(5, TimeUnit.SECONDS));
                assertTrue(System.nanoTime() - changed < 2_000_000_000L, "the long poll answered as the digest moved");

                // The roll token stops working (revoked, ended): the client logs in again and keeps watching.
                synchronized (lock) {
                    state[0] = "d3";
                    state[1] = "three";
                    state[2] = "rlt_workload2";
                    lock.notifyAll();
                }
                assertEquals("three", seen.poll(5, TimeUnit.SECONDS));
                assertEquals(2, logins.get());
                assertNull(seen.poll(200, TimeUnit.MILLISECONDS), "an unchanged digest delivered again");
                assertTrue(w.running());
            }
            // Stopped: a change reaches nobody.
            synchronized (lock) {
                state[0] = "d4";
                state[1] = "four";
                lock.notifyAll();
            }
            assertNull(seen.poll(300, TimeUnit.MILLISECONDS));
        }
    }

    /** A server without long polls answers at once: the watch asks again every `every`. */
    @Test
    void aWatchPollsAServerThatAnswersAtOnce() throws Exception {
        AtomicInteger digest = new AtomicInteger(1);
        AtomicInteger digests = new AtomicInteger();
        AtomicBoolean broken = new AtomicBoolean();
        try (FakeRolld rolld = new FakeRolld(r -> {
            if (r.path.equals(ENV + "/digest")) {
                digests.incrementAndGet();
                r.answer(200, Map.of("digest", "d" + digest.get()));
            } else if (r.path.equals(ENV + "/values")) {
                // Once broken (a link down for a moment): the next read resolves, the digest unchanged.
                if (broken.getAndSet(false)) {
                    r.answer(200, Map.of("values", Map.of(), "problems", List.of(Map.of("key", "A", "problem", "the link didn't answer")), "leases", List.of()));
                } else {
                    r.answer(200, FakeRolld.values(Map.of("A", "v" + digest.get()), List.of()));
                }
            } else {
                r.answer(404, Map.of("error", "not found"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").build();
            BlockingQueue<String> seen = new LinkedBlockingQueue<>();
            BlockingQueue<RuntimeException> errors = new LinkedBlockingQueue<>();
            try (Watch w = c.watch("production", WatchOptions.of(v -> seen.add(v.get("A"))).every(Duration.ofMillis(20)).onError(errors::add))) {
                assertEquals("v1", seen.poll(5, TimeUnit.SECONDS));
                // A change that doesn't resolve keeps what's running, says why, and is read again
                // after a backoff, though the digest doesn't move again.
                broken.set(true);
                digest.set(2);
                RollSecretsException e = (RollSecretsException) errors.poll(5, TimeUnit.SECONDS);
                assertEquals(409, e.status());
                assertEquals("unresolved", e.code());
                assertEquals("v2", seen.poll(5, TimeUnit.SECONDS));
                int before = digests.get();
                Thread.sleep(200);
                int asked = digests.get() - before;
                assertTrue(asked >= 2 && asked <= 15, "paced by `every`, not spinning: " + asked);
                assertTrue(w.running());
            }
            assertTrue(rolld.seen.stream().anyMatch(s -> s.contains("since=d1&wait=25")), "it asked for a long poll");
        }
    }

    /**
     * A watch whose values read fails after the digest moved waits before asking again (here a
     * 429's Retry-After), rather than going digest, values, failure as fast as the round trip allows.
     */
    @Test
    void aWatchWaitsAfterAFailedRead() throws Exception {
        AtomicInteger digest = new AtomicInteger(1);
        AtomicLong refused = new AtomicLong(); // when the first 429 went out
        AtomicLong lastRead = new AtomicLong();
        List<Long> digests = java.util.Collections.synchronizedList(new ArrayList<>());
        java.util.concurrent.atomic.AtomicBoolean limited = new java.util.concurrent.atomic.AtomicBoolean();
        try (FakeRolld rolld = new FakeRolld(r -> {
            if (r.path.equals(ENV + "/digest")) {
                digests.add(System.nanoTime());
                r.answer(200, Map.of("digest", "d" + digest.get()));
            } else if (r.path.startsWith(ENV + "/values")) {
                lastRead.set(System.nanoTime());
                if (limited.get()) {
                    refused.compareAndSet(0, System.nanoTime());
                    r.header("Retry-After", "1");
                    r.answer(429, Map.of("error", "too many reads", "code", "rate_limited"));
                } else {
                    r.answer(200, FakeRolld.values(Map.of("A", "v" + digest.get()), List.of()));
                }
            } else {
                r.answer(404, Map.of("error", "not found"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").build();
            BlockingQueue<String> seen = new LinkedBlockingQueue<>();
            BlockingQueue<RuntimeException> errors = new LinkedBlockingQueue<>();
            try (Watch w = c.watch("production", WatchOptions.of(v -> seen.add(v.get("A"))).every(Duration.ofMillis(5)).onError(errors::add))) {
                assertEquals("v1", seen.poll(5, TimeUnit.SECONDS));
                limited.set(true);
                digest.set(2);
                RollSecretsException e = (RollSecretsException) errors.poll(5, TimeUnit.SECONDS);
                assertEquals(429, e.status());
                assertEquals(Duration.ofSeconds(1), e.retryAfter());
                Thread.sleep(600);
                // The digest still differs from what the watch holds, but nothing was asked meanwhile.
                assertTrue(digests.stream().noneMatch(t -> t - refused.get() > 0), "asked again before Retry-After");
                limited.set(false);
                assertEquals("v2", seen.poll(5, TimeUnit.SECONDS));
                assertTrue(lastRead.get() - refused.get() >= 950_000_000L, "waited out Retry-After");
                assertTrue(w.running());
            }
        }
    }

    /**
     * Values are kept for cacheTtl, revalidated with their digest (a 304 keeps them; here a rolld
     * without delta reads), and never kept when they hold dynamic credentials.
     */
    @Test
    void valuesAreCachedAndRevalidatedWithTheirDigest() throws Exception {
        String[] state = {"d1", "1"};
        List<String> dynamic = new ArrayList<>();
        List<String> asked = new ArrayList<>();
        try (FakeRolld rolld = new FakeRolld(r -> {
            if (r.path.endsWith("/values/delta")) {
                r.answer(404, Map.of("error", "no route"));
                return;
            }
            String tag = r.header("If-None-Match");
            synchronized (asked) {
                asked.add(String.valueOf(tag));
            }
            assertEquals("1", r.query.get("digest"));
            r.header("ETag", "\"" + state[0] + "\"");
            if (("\"" + state[0] + "\"").equals(tag)) {
                r.answer(304, null);
                return;
            }
            r.answer(200, FakeRolld.values(Map.of("A", state[1]), List.copyOf(dynamic)));
        })) {
            AtomicLong now = new AtomicLong();
            Clock clock = new Clock() {
                public java.time.ZoneId getZone() { return ZoneOffset.UTC; }
                public Clock withZone(java.time.ZoneId z) { return this; }
                public Instant instant() { return Instant.ofEpochMilli(now.get()); }
            };
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a")
                    .cacheTtl(Duration.ofSeconds(20)).clock(clock).build();
            assertEquals("1", c.values("production").get("A"));
            assertEquals("1", c.values("production").get("A"));
            assertEquals(List.of("null"), asked, "within the TTL, from memory");

            now.addAndGet(25_000);
            assertEquals("1", c.values("production").get("A"));
            assertEquals(List.of("null", "\"d1\""), asked, "revalidated: a 304");

            now.addAndGet(25_000);
            state[0] = "d2";
            state[1] = "2";
            dynamic.add("PW");
            assertEquals("2", c.values("production").get("A"));
            assertEquals("2", c.values("production").get("A"));
            assertEquals(4, asked.size(), "a change, then dynamic credentials read every time");

            // cacheSize 1: reading a second folder drops the first.
            dynamic.clear();
            RollSecrets small = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a")
                    .cacheTtl(Duration.ofSeconds(20)).cacheSize(1).clock(clock).build();
            small.values("production");
            small.values("production", "/other");
            small.values("production");
            assertEquals(7, asked.size(), "the root was read again");
        }
    }

    /**
     * After a one-key change a watch reads only what changed ({@code …/values/delta}: each key's
     * stamp is its version, the basis fixed) and hands on the whole folder; an older rolld (a 404
     * on the route) is read in full.
     */
    @Test
    void aWatchReadsAChangeThroughTheDeltaAndAnOlderRolldInFull() throws Exception {
        Map<String, String> values = new java.util.TreeMap<>(Map.of("A", "1", "B", "2"));
        Map<String, Integer> versions = new java.util.TreeMap<>(Map.of("A", 1, "B", 1));
        boolean[] route = {true};
        List<List<String>> deltas = new ArrayList<>();
        AtomicInteger full = new AtomicInteger();
        try (FakeRolld rolld = new FakeRolld(r -> {
            synchronized (values) {
                StringBuilder digest = new StringBuilder("d");
                versions.forEach((k, v) -> digest.append(k).append(v));
                if (r.path.equals(ENV + "/digest")) {
                    r.answer(200, Map.of("digest", digest.toString()));
                } else if (r.path.equals(ENV + "/values")) {
                    full.incrementAndGet();
                    r.answer(200, FakeRolld.values(new java.util.LinkedHashMap<>(values), List.of()));
                } else if (r.path.equals(ENV + "/values/delta") && route[0]) {
                    Map<String, Object> claim = r.json();
                    boolean delta = "b1".equals(claim.get("basis"));
                    Map<String, Object> held = Json.obj(claim, "stamps") == null ? Map.of() : Json.obj(claim, "stamps");
                    Map<String, Object> changed = new java.util.LinkedHashMap<>();
                    Map<String, Object> stamps = new java.util.LinkedHashMap<>();
                    values.forEach((k, v) -> {
                        String stamp = String.valueOf(versions.get(k));
                        if (!delta || !stamp.equals(held.get(k))) {
                            changed.put(k, v);
                            stamps.put(k, stamp);
                        }
                    });
                    deltas.add(new ArrayList<>(changed.keySet()));
                    Map<String, Object> a = FakeRolld.values(changed, List.of());
                    a.put("delta", delta);
                    a.put("digest", digest.toString());
                    a.put("basis", "b1");
                    a.put("removed", List.of());
                    a.put("stamps", stamps);
                    // Lists are the whole folder's, also in a delta.
                    a.put("plain", values.keySet().stream().filter(k -> k.startsWith("HOST")).collect(java.util.stream.Collectors.toList()));
                    r.answer(200, a);
                } else {
                    r.answer(404, Map.of("error", "not found"));
                }
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").build();
            BlockingQueue<Values> seen = new LinkedBlockingQueue<>();
            try (Watch w = c.watch("production", WatchOptions.of(seen::add).every(Duration.ofMillis(20)))) {
                assertEquals(Map.of("A", "1", "B", "2"), seen.poll(5, TimeUnit.SECONDS).values());
                synchronized (values) {
                    values.put("B", "3");
                    versions.put("B", 2);
                    values.put("HOST", "fake-host");
                    versions.put("HOST", 1);
                }
                Values merged = seen.poll(5, TimeUnit.SECONDS);
                assertEquals(Map.of("A", "1", "B", "3", "HOST", "fake-host"), merged.values());
                assertEquals(List.of("HOST"), merged.plain(), "the newest answer's lists");
                synchronized (values) {
                    assertEquals(List.of(List.of("A", "B"), List.of("B", "HOST")), deltas, "only B and HOST came back, merged into what the watch held");
                    assertEquals(0, full.get());
                    route[0] = false;
                    values.put("A", "9");
                    versions.put("A", 2);
                }
                assertEquals(Map.of("A", "9", "B", "3", "HOST", "fake-host"), seen.poll(5, TimeUnit.SECONDS).values());
                assertEquals(1, full.get(), "a 404 reads in full");
                assertTrue(w.running());
            }
        }
    }

    /** One key, errors with roll's code, and nothing printable that holds a value. */
    @Test
    void getReadsOneKeyAndNothingPrintsAValue() throws Exception {
        try (FakeRolld rolld = new FakeRolld(r -> {
            switch (r.path) {
                case "/v1/secrets/whoami":
                    r.answer(200, Map.of("project", "prj_a"));
                    return;
                case ENV + "/secrets/API_KEY/value":
                    assertEquals("/svc", r.query.get("path"));
                    r.answer(200, Map.of("value", "fake-value-123", "problems", List.of()));
                    return;
                case ENV + "/secrets/BROKEN/value":
                    r.answer(200, Map.of("value", "", "problems", List.of(Map.of("key", "BROKEN", "problem", "a reference to nothing"))));
                    return;
                case ENV + "/values": {
                    Map<String, Object> a = FakeRolld.values(Map.of("API_KEY", "fake-value-123", "DB_HOST", "fake-host"), List.of());
                    a.put("linked", List.of("DB_HOST"));
                    a.put("links", List.of(Map.of("name", "DB_HOST", "kind", "postgres", "ref", "pg_fake")));
                    a.put("plain", List.of("DB_HOST"));
                    a.put("sensitive", List.of("API_KEY"));
                    a.put("followed", List.of(Map.of("name", "CACHE_URL", "kind", "redis", "parent", "rds_fake", "field", "url")));
                    r.answer(200, a);
                    return;
                }
                case "/v1/secrets/projects/prj_a/environments/preview/digest":
                    r.answer(403, Map.of("error", "whoever set up these placeholders can't reveal here any more", "code", "maker_unreachable"));
                    return;
                case "/v1/secrets/projects/prj_a/environments/ended/digest":
                    r.answer(410, Map.of("error", "this environment has ended", "code", "gone"));
                    return;
                case "/v1/secrets/projects/prj_a/environments/proxied/digest":
                    r.answerText(502, "<html>bad gateway</html>");
                    return;
                default:
                    r.answer(403, Map.of("error", "this token can't read production", "code", "forbidden"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url() + "/").token("rlt_fake").build();
            assertEquals("fake-value-123", c.get("production", "/svc", "API_KEY"));
            assertEquals("prj_a", c.projectId());
            RollSecretsException unresolved = assertThrows(RollSecretsException.class, () -> c.get("production", "", "BROKEN"));
            assertEquals("unresolved", unresolved.code());
            RollSecretsException forbidden = assertThrows(RollSecretsException.class, () -> c.digest("staging", ""));
            assertEquals(403, forbidden.status());
            assertEquals("forbidden", forbidden.code());
            assertEquals("this token can't read production", forbidden.getMessage());
            RollSecretsException maker = assertThrows(RollSecretsException.class, () -> c.digest("preview", ""));
            assertEquals(List.of(403, "maker_unreachable"), List.of(maker.status(), maker.code()));
            RollSecretsException gone = assertThrows(RollSecretsException.class, () -> c.digest("ended", ""));
            assertEquals(List.of(410, "gone", "this environment has ended"), List.of(gone.status(), gone.code(), gone.getMessage()));
            // No JSON: the status says it (Java's HttpClient has no reason phrase).
            RollSecretsException proxied = assertThrows(RollSecretsException.class, () -> c.digest("proxied", ""));
            assertEquals(List.of(502, "HTTP 502"), List.of(proxied.status(), proxied.getMessage()));
            assertNull(proxied.code());

            Values v = c.values("production");
            assertEquals("fake-value-123", v.get("API_KEY"));
            assertEquals(List.of(new Linked("DB_HOST", "postgres", "pg_fake")), v.links());
            assertEquals(List.of("DB_HOST"), v.plain());
            assertEquals(List.of("API_KEY"), v.sensitive());
            assertEquals(List.of(new Followed("CACHE_URL", "redis", "rds_fake", "url")), v.followed());
            assertEquals(List.of(), v.withheld(), "a list the answer didn't carry is empty");
            assertTrue(v.toString().contains("API_KEY"));
            assertFalse(v.toString().contains("fake-value-123"));
            assertFalse(c.toString().contains("rlt_fake"));
            assertThrows(UnsupportedOperationException.class, () -> v.values().put("B", "x"));
        }
    }

    /**
     * Transit sends bytes as base64 and decrypts back to the same bytes, as the other clients do;
     * a context is bound in, a refused key is roll's error, and nothing printable holds plaintext,
     * an input or the token.
     */
    @Test
    void transitRoundTripsBytesUnderItsContextAndPrintsNoPlaintext() throws Exception {
        String keys = "/v1/secrets/projects/prj_a/transit/";
        List<Map<String, Object>> sent = new ArrayList<>();
        try (FakeRolld rolld = new FakeRolld(r -> {
            Map<String, Object> b = r.body.isEmpty() ? Map.of() : r.json();
            synchronized (sent) {
                sent.add(b);
            }
            Object context = b.getOrDefault("context", "");
            // A server that "encrypts" by echoing with the context alongside: enough to check the
            // encoding both ways and that the context goes with both calls.
            switch (r.path) {
                case "/v1/secrets/projects/prj_a/transit/cards/encrypt":
                    r.answer(200, Map.of("ciphertext", "roll:v1:" + b.get("plaintext") + ":" + context));
                    return;
                case "/v1/secrets/projects/prj_a/transit/cards/decrypt": {
                    String[] ct = ((String) b.get("ciphertext")).split(":", 4);
                    if (!ct[3].equals(context)) {
                        r.answer(400, Map.of("error", "the ciphertext doesn't open under this key and context"));
                        return;
                    }
                    r.answer(200, Map.of("plaintext", ct[2]));
                    return;
                }
                case "/v1/secrets/projects/prj_a/transit/cards/sign":
                    r.answer(200, Map.of("signature", "roll:v2:sig-" + b.get("input")));
                    return;
                case "/v1/secrets/projects/prj_a/transit/cards/verify":
                    r.answer(200, Map.of("valid", ("roll:v2:sig-" + b.get("input")).equals(b.get("signature"))));
                    return;
                case "/v1/secrets/projects/prj_a/transit/cards/hmac":
                    r.answer(200, Map.of("hmac", "roll:v2:hmac-" + b.get("input")));
                    return;
                case "/v1/secrets/projects/prj_a/transit/cards/public":
                    r.answer(200, List.of(
                            Map.of("version", 1, "public_key", "ZmFrZS1wdWJsaWMta2V5LTE=", "pem", "-----BEGIN PUBLIC KEY-----\nfake1\n-----END PUBLIC KEY-----\n",
                                    "jwk", Map.of("kty", "OKP", "crv", "Ed25519", "x", "ZmFrZS0x", "kid", "cards:v1", "alg", "EdDSA", "use", "sig")),
                            Map.of("version", 2, "public_key", "ZmFrZS1wdWJsaWMta2V5LTI=", "pem", "-----BEGIN PUBLIC KEY-----\nfake2\n-----END PUBLIC KEY-----\n",
                                    "jwk", Map.of("kty", "OKP", "crv", "Ed25519", "x", "ZmFrZS0y", "kid", "cards:v2", "alg", "EdDSA", "use", "sig"))));
                    return;
                default:
                    r.answer(403, Map.of("error", "this token can't use the key payroll", "code", "forbidden"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake_transit").project("prj_a").build();
            Transit cards = c.transit("cards");

            String ct = cards.encrypt("héllo ✓", "order:42");
            assertEquals(Map.of("plaintext", "aMOpbGxvIOKckw==", "context", "order:42"), sent.get(0));
            assertEquals("héllo ✓", new String(cards.decrypt(ct, "order:42"), StandardCharsets.UTF_8));
            RollSecretsException elsewhere = assertThrows(RollSecretsException.class, () -> cards.decrypt(ct, "order:43"));
            assertEquals(400, elsewhere.status());

            byte[] raw = {0, (byte) 255, (byte) 128, 7};
            String bare = cards.encrypt(raw);
            assertFalse(sent.get(sent.size() - 1).containsKey("context"), "no context isn't sent");
            assertTrue(java.util.Arrays.equals(raw, cards.decrypt(bare)));

            String sig = cards.sign("fake-webhook-body");
            assertTrue(sig.startsWith("roll:v2:"));
            assertTrue(cards.verify("fake-webhook-body", sig));
            assertFalse(cards.verify("fake-webhook-body-changed", sig));
            assertEquals(cards.hmac("fake@example.com"), cards.hmac("fake@example.com".getBytes(StandardCharsets.UTF_8)));

            List<TransitPublicKey> pub = cards.publicKeys();
            assertEquals(List.of(1, 2), pub.stream().map(TransitPublicKey::version).collect(java.util.stream.Collectors.toList()));
            assertEquals("cards:v2", pub.get(1).jwk().get("kid"));
            assertEquals("ZmFrZS1wdWJsaWMta2V5LTI=", pub.get(1).publicKey());

            String plaintext = "fake-card-4242-4242";
            String encoded = Base64.getEncoder().encodeToString(plaintext.getBytes(StandardCharsets.UTF_8));
            Transit payroll = c.transit("payroll");
            RollSecretsException refused = assertThrows(RollSecretsException.class, () -> payroll.encrypt(plaintext, "order:42"));
            assertEquals(403, refused.status());
            assertEquals("forbidden", refused.code());
            assertEquals("this token can't use the key payroll", refused.getMessage());
            for (RuntimeException e : List.of(refused,
                    assertThrows(RollSecretsException.class, () -> payroll.sign(plaintext)),
                    assertThrows(RollSecretsException.class, () -> payroll.decrypt("roll:v1:" + encoded + ":")))) {
                java.io.StringWriter trace = new java.io.StringWriter();
                e.printStackTrace(new java.io.PrintWriter(trace));
                for (String secret : List.of(plaintext, encoded, "rlt_fake_transit")) {
                    assertFalse(trace.toString().contains(secret), "an error shows " + secret);
                }
            }
            for (Object printed : List.of(cards, payroll, c)) {
                assertFalse(printed.toString().contains("rlt_fake_transit"));
            }
            assertEquals("Transit[cards]", cards.toString());
        }
    }

    /**
     * A key's record (a link shows its kind only), its stored value and TOTP code, and the values
     * as a file or with references as written: cacheTtl keeps none of the reveals.
     */
    @Test
    void aKeysRecordStoredValueAndCodeAndTheValuesAsAFile() throws Exception {
        AtomicInteger reveals = new AtomicInteger();
        String secrets = ENV + "/secrets/";
        try (FakeRolld rolld = new FakeRolld(r -> {
            boolean asWritten = "false".equals(r.query.get("resolve"));
            if (r.path.equals(ENV + "/values")) {
                if (r.query.containsKey("format")) {
                    r.answerText(200, r.query.get("format") + ": A=fake-1\n");
                    return;
                }
                r.header("ETag", "\"d1\"");
                r.answer(200, FakeRolld.values(Map.of("A", asWritten ? "${development.FAKE_URL}" : "fake-resolved"), List.of()));
                return;
            }
            String key = r.path.startsWith(secrets) ? r.path.substring(secrets.length()) : "";
            if (!"/api".equals(r.query.get("path"))) {
                r.answer(404, Map.of("error", "not found"));
                return;
            }
            switch (key) {
                case "A":
                    r.answer(200, Map.of("key", "A", "path", "/api", "type", "shared", "version", 3, "comment", "made up", "tags", List.of("fake"),
                            "source", Map.of("kind", "own"), "updated_at", 1, "updated_by", "rlt_fake", "fp", "fp_fake"));
                    return;
                case "B":
                    r.answer(200, Map.of("key", "B", "path", "/api", "type", "shared", "version", 1, "tags", List.of(),
                            "link", Map.of("kind", "postgres", "ref", "pg_fake", "field", "url", "mode", "live"),
                            "source", Map.of("kind", "base", "environment", "development"), "updated_at", 2, "updated_by", "rlt_fake", "expires_at", 99));
                    return;
                case "A/value":
                    reveals.incrementAndGet();
                    r.answer(200, Map.of("value", asWritten ? "${development.FAKE_URL}" : "fake-resolved", "problems", List.of()));
                    return;
                case "HIDDEN/value":
                    r.answer(200, Map.of("value", "", "problems", List.of(Map.of("key", "HIDDEN", "problem", "sensitive: only roll's runtimes read it"))));
                    return;
                case "OTP/totp":
                    r.answer(200, Map.of("code", "123456", "expires_at", 60_000, "period", 30));
                    return;
                default:
                    r.answer(404, Map.of("error", "no secret " + key + " in production:/api"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").cacheTtl(Duration.ofHours(1)).build();
            SecretInfo a = c.secret("production", "/api", "A");
            assertEquals(List.of(3L, "made up", List.of("fake")), List.of(a.version(), a.comment(), a.tags()));
            assertEquals(new Source("own", null, null, null), a.source());
            assertNull(a.linkKind());
            assertNull(a.expiresAt());
            SecretInfo b = c.secret("production", "/api", "B");
            assertEquals("postgres", b.linkKind());
            assertEquals(new Source("base", "development", null, null), b.source());
            assertEquals(99L, b.expiresAt());
            assertNull(c.secret("production", "/api", "NOPE"), "a missing key is null");

            assertEquals("${development.FAKE_URL}", c.storedValue("production", "/api", "A"), "the reference as written");
            c.storedValue("production", "/api", "A");
            assertEquals(2, reveals.get(), "never kept, whatever cacheTtl says");
            RollSecretsException hidden = assertThrows(RollSecretsException.class, () -> c.storedValue("production", "/api", "HIDDEN"));
            assertEquals(List.of(409, "unresolved", "HIDDEN doesn't read: sensitive: only roll's runtimes read it"),
                    List.of(hidden.status(), hidden.code(), hidden.getMessage()));
            assertEquals(404, assertThrows(RollSecretsException.class, () -> c.storedValue("production", "/api", "NOPE")).status());

            assertEquals(new Totp("123456", 60_000, 30), c.totp("production", "/api", "OTP"));

            assertEquals("dotenv: A=fake-1\n", c.export("production", "", "dotenv"));
            assertEquals("kubernetes: A=fake-1\n", c.export("production", "", "kubernetes", false, false));
            assertTrue(rolld.seen.contains("GET " + ENV + "/values?format=kubernetes&resolve=false&dynamic=false"), String.valueOf(rolld.seen));
            assertEquals("${development.FAKE_URL}", c.values("production", "", true, false).get("A"));
            assertEquals("fake-resolved", c.values("production").get("A"), "resolve=false is a folder of its own in the cache");
            assertEquals("${development.FAKE_URL}", c.values("production", "", true, false).get("A"));
            assertEquals(1, rolld.seen.stream().filter(x -> x.endsWith("/values?resolve=false&digest=1")).count(), "kept");
        }
    }

    /**
     * set and delete write one key's shared value and drop the kept answers; a missing key is no
     * change, and approval_required is an error without the value.
     */
    @Test
    void setAndDeleteWriteOneKeyAndDropTheCache() throws Exception {
        Map<String, String> stored = new java.util.TreeMap<>(Map.of("A", "1"));
        AtomicInteger generation = new AtomicInteger();
        AtomicInteger reads = new AtomicInteger();
        boolean[] protectedEnv = {false};
        List<Map<String, Object>> writes = new ArrayList<>();
        try (FakeRolld rolld = new FakeRolld(r -> {
            synchronized (stored) {
                if (r.path.endsWith("/values/delta")) {
                    r.answer(404, Map.of("error", "no route"));
                    return;
                }
                if (r.path.equals(ENV + "/values")) {
                    reads.incrementAndGet();
                    // PW is a dynamic link's: dynamic=false leaves it out and names it.
                    boolean noDynamic = "false".equals(r.query.get("dynamic"));
                    Map<String, Object> v = new java.util.LinkedHashMap<>(stored);
                    if (!noDynamic) {
                        v.put("PW", "fake-issued");
                    }
                    Map<String, Object> a = FakeRolld.values(v, List.of("PW"));
                    a.put("leases", noDynamic ? List.of() : List.of("lse_fake"));
                    r.header("ETag", "\"g" + generation.get() + "\"");
                    r.answer(200, a);
                    return;
                }
                String key = r.path.substring(r.path.lastIndexOf('/') + 1);
                if (!"/api".equals(r.query.get("path"))) {
                    r.answer(400, Map.of("error", "no path"));
                    return;
                }
                if (protectedEnv[0]) {
                    r.answer(409, Map.of("error", "production is protected: open a change request", "code", "approval_required"));
                    return;
                }
                if (r.method.equals("DELETE") && !stored.containsKey(key)) {
                    r.answer(404, Map.of("error", "no secret " + key + " in production:/api"));
                    return;
                }
                Map<String, Object> change = Map.of("seq", generation.incrementAndGet(), "environment", "production", "path", "/api", "message", "",
                        "by", "rlt_fake", "at", 0, "keys", 1, "kind", "write");
                Map<String, Object> answer = new java.util.LinkedHashMap<>(Map.of("change", change, "warnings", List.of()));
                if (r.method.equals("PUT")) {
                    Map<String, Object> body = r.json();
                    writes.add(body);
                    stored.put(key, (String) body.get("value"));
                    answer.put("secret", Map.of("id", "sec_fake", "key", key, "version", 2, "tags", List.of()));
                } else {
                    stored.remove(key);
                }
                r.answer(200, answer);
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").cacheTtl(Duration.ofHours(1)).build();
            Values before = c.values("production", "", false);
            assertEquals(List.of(Map.of("A", "1"), List.of("PW"), List.of()), List.of(before.values(), before.dynamic(), before.leases()));
            c.values("production", "", false);
            assertEquals(1, reads.get(), "no credential in it, so it's kept");

            Written w = c.set("production", "/api", "B", "fake-value-1", "made up", null);
            assertEquals(2L, w.secret().version());
            assertEquals(1L, w.change().seq());
            Map<String, Object> sent = writes.get(0);
            assertEquals(List.of("value", "link", "comment"), List.copyOf(sent.keySet()));
            assertEquals(java.util.Arrays.asList("fake-value-1", null, "made up"), new ArrayList<>(sent.values()), "link: null replaces a link");
            assertEquals("fake-value-1", c.values("production", "", false).get("B"), "a set drops the cache");

            assertEquals(new Deleted(true, new Change(2, "production", "/api", "", "rlt_fake", 0, 1, "write")), c.delete("production", "/api", "B"));
            assertNull(c.values("production", "", false).get("B"), "a delete drops the cache");
            assertEquals(new Deleted(false, null), c.delete("production", "/api", "B"), "a missing key is no change");

            protectedEnv[0] = true;
            RollSecretsException e = assertThrows(RollSecretsException.class, () -> c.set("production", "/api", "C", "fake-value-2"));
            assertEquals(List.of(409, "approval_required"), List.of(e.status(), e.code()));
            java.io.StringWriter trace = new java.io.StringWriter();
            e.printStackTrace(new java.io.PrintWriter(trace));
            assertFalse(trace.toString().contains("fake-value-2"), "the value is in no error");
        }
    }

    /** Read-your-writes across regions: a malformed or smaller {@code X-Roll-Seq} never replaces the newest. */
    @Test
    void aWritesSeqIsSentBackOnLaterReads() throws Exception {
        List<String> answers = java.util.Arrays.asList("1" + "0".repeat(20), "7", "5", null);
        List<String> sent = java.util.Collections.synchronizedList(new ArrayList<>());
        try (FakeRolld rolld = new FakeRolld(r -> {
            int n = sent.size();
            sent.add(String.valueOf(r.header("X-Roll-Min-Seq")));
            if (n < answers.size() && answers.get(n) != null) {
                r.header("X-Roll-Seq", answers.get(n));
            }
            if (r.method.equals("PUT")) {
                r.answer(200, Map.of("warnings", List.of(), "secret", Map.of("id", "sec_fake", "key", "A", "version", 1, "tags", List.of())));
            } else {
                r.answer(200, FakeRolld.values(Map.of(), List.of()));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").build();
            c.values("production");
            c.set("production", "", "A", "fake-value");
            c.values("production");
            c.values("production");
            assertEquals(List.of("null", "null", "7", "7"), sent);
        }
    }

    @Test
    void totpCodesMatchRfc6238ForSha1Sha256AndSha512() {
        // RFC 6238, Appendix B: each algorithm's own test seed, 8 digits, 30 s steps.
        String[][] seeds = {{"SHA1", "12345678901234567890"}, {"SHA256", "12345678901234567890123456789012"},
            {"SHA512", "1234567890".repeat(6) + "1234"}};
        Object[][] vectors = {
            {59L, new String[] {"94287082", "46119246", "90693936"}},
            {1111111109L, new String[] {"07081804", "68084774", "25091201"}},
            {1234567890L, new String[] {"89005924", "91819424", "93441116"}},
            {20000000000L, new String[] {"65353130", "77737706", "47863826"}},
        };
        for (int i = 0; i < seeds.length; i++) {
            String uri = "otpauth://totp/roll:test?secret=" + base32(seeds[i][1]) + "&algorithm=" + seeds[i][0] + "&digits=8";
            for (Object[] v : vectors) {
                assertEquals(((String[]) v[1])[i], Totp.at(uri, Instant.ofEpochSecond((Long) v[0])).code(), seeds[i][0] + " at " + v[0]);
            }
        }
        // Bare base32: SHA1, 6 digits, 30 s.
        assertEquals(new Totp("287082", 60_000, 30), Totp.at("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", Instant.ofEpochMilli(59_500)));
        IllegalArgumentException digits = assertThrows(IllegalArgumentException.class,
                () -> Totp.at("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9"));
        assertEquals("digits must be 6–8", digits.getMessage());
        IllegalArgumentException bad = assertThrows(IllegalArgumentException.class, () -> Totp.at("fake-seed-!!"));
        assertFalse(bad.getMessage().contains("fake-seed"), "an error never quotes the seed");
    }

    static String base32(String s) {
        StringBuilder bits = new StringBuilder();
        for (byte b : s.getBytes(StandardCharsets.US_ASCII)) {
            bits.append(String.format("%8s", Integer.toBinaryString(b & 0xff)).replace(' ', '0'));
        }
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < bits.length(); i += 5) {
            String chunk = bits.substring(i, Math.min(i + 5, bits.length()));
            out.append("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".charAt(Integer.parseInt((chunk + "0000").substring(0, 5), 2)));
        }
        return out.toString();
    }

    @Test
    void jsonRoundTripsTheShapesTheClientUses() {
        Map<String, Object> o = Json.object("{\"a\":\"\\u00e9\\n\\\"x\\\"\",\"b\":[1,2.5,true,null],\"c\":{}}");
        assertEquals("é\n\"x\"", o.get("a"));
        assertEquals(java.util.Arrays.asList(1L, 2.5, true, null), o.get("b"));
        assertEquals(o, Json.object(Json.write(o)));
        RuntimeException bad = assertThrows(IllegalArgumentException.class, () -> Json.object("{\"k\":\"fake-value-123\""));
        assertFalse(bad.getMessage().contains("fake-value-123"));
    }

    /** The cases {@code roll run --watch} and every client check (sdk/testdata/lease-schedule.json). */
    @Test
    void theRenewalScheduleMatchesEveryClients() throws Exception {
        Map<String, Object> f = Json.object(java.nio.file.Files.readString(java.nio.file.Path.of("../../testdata/lease-schedule.json")));
        java.util.function.Function<Object, Long> num = x -> x instanceof Number n ? n.longValue() : null;
        for (Map<String, Object> c : Json.objects(f, "renew")) {
            assertEquals(num.apply(c.get("in")), LeaseSchedule.renewIn(num.apply(c.get("end")), Json.num(c, "now"), LeaseSchedule.RENEW_EVERY_MS), c.toString());
        }
        for (Map<String, Object> c : Json.objects(f, "retry")) {
            double random = ((Number) c.get("random")).doubleValue();
            assertEquals(num.apply(c.get("in")), LeaseSchedule.retryIn((int) Json.num(c, "failures"), num.apply(c.get("end")), Json.num(c, "now"), num.apply(c.get("retry_after")), random), c.toString());
        }
        for (Map<String, Object> c : Json.objects(f, "retryable")) {
            assertEquals(c.get("retry"), LeaseSchedule.retryable((int) Json.num(c, "status")), c.toString());
            assertEquals(c.get("reread"), LeaseSchedule.rereads((int) Json.num(c, "status")), c.toString());
        }
    }

    /**
     * A lease the answer says ends in 1.5 s is renewed at two thirds of that (not at once, nor every
     * {@code renewEvery}); with {@code revokeOnStop}, the lease a change replaced is revoked, and
     * the last one when the watch is closed.
     */
    @Test
    void aWatchRenewsBeforeTheEndAndRevokesOnStop() throws Exception {
        AtomicInteger n = new AtomicInteger(1);
        List<Long> renewed = java.util.Collections.synchronizedList(new ArrayList<>());
        List<String> revoked = java.util.Collections.synchronizedList(new ArrayList<>());
        try (FakeRolld rolld = new FakeRolld(r -> {
            String lease = "lse_" + n.get();
            if (r.path.equals(ENV + "/digest")) {
                r.answer(200, Map.of("digest", "d" + n.get()));
            } else if (r.path.equals(ENV + "/values")) {
                r.answer(200, Map.of("values", Map.of("API_KEY", "fake-key-" + lease), "problems", List.of(), "leases", List.of(lease), "lease_ends", Map.of(lease, System.currentTimeMillis() + 1500)));
            } else if (r.path.endsWith("/renew")) {
                renewed.add(System.nanoTime());
                r.answer(200, Map.of("id", lease, "expires_at", System.currentTimeMillis() + 600_000));
            } else if (r.method.equals("DELETE")) {
                revoked.add(r.path.substring(r.path.lastIndexOf('/') + 1));
                r.answer(204, null);
            } else {
                r.answer(404, Map.of("error", "not found"));
            }
        })) {
            RollSecrets c = RollSecrets.builder(k -> null).api(rolld.url()).token("rlt_fake").project("prj_a").build();
            BlockingQueue<List<String>> seen = new LinkedBlockingQueue<>();
            long began = System.nanoTime();
            try (Watch w = c.watch("production", WatchOptions.of(v -> seen.add(v.leases())).every(Duration.ofMillis(20)).renewEvery(Duration.ofMillis(10)).revokeOnStop(true))) {
                assertEquals(List.of("lse_1"), seen.poll(5, TimeUnit.SECONDS));
                assertTrue(w.running());
                for (long t = System.nanoTime(); renewed.isEmpty() && System.nanoTime() - t < 5_000_000_000L; ) {
                    Thread.sleep(5);
                }
                Thread.sleep(100);
                assertEquals(1, renewed.size(), "renewed once: the renewal's answer says when it ends");
                assertTrue(renewed.get(0) - began >= 900_000_000L, "renewed at two thirds of its 1.5 s, not at once");
                n.set(2);
                assertEquals(List.of("lse_2"), seen.poll(5, TimeUnit.SECONDS));
                for (long t = System.nanoTime(); revoked.isEmpty() && System.nanoTime() - t < 5_000_000_000L; ) {
                    Thread.sleep(5);
                }
                assertEquals(List.of("lse_1"), List.copyOf(revoked));
            }
            assertEquals(List.of("lse_1", "lse_2"), List.copyOf(revoked));
        }
    }
}
