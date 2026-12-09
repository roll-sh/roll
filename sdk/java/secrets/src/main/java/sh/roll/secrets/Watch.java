package sh.roll.secrets;

import java.time.Duration;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ThreadLocalRandom;
import java.util.function.Supplier;

/**
 * A running {@link RollSecrets#watch}: a daemon thread that follows the digest. {@link #close()}
 * stops it; nothing is called back once it returns.
 */
public final class Watch implements AutoCloseable {
    /** A long poll's wait, the server's most. */
    private static final Duration WAIT = Duration.ofSeconds(25);

    private final RollSecrets client;
    private final String env;
    private final WatchOptions o;
    private final Thread thread;
    private final Object lock = new Object();
    /** The last answer and its stamps, so a change reads only what changed (`…/values/delta`). */
    private final RollSecrets.Held held = new RollSecrets.Held();
    /** Leases handed to {@code onChange} and not revoked ({@code revokeOnStop}); under {@link #lock}. */
    private final Set<String> handed = new LinkedHashSet<>();
    private volatile boolean stopped;
    /** A lease that can't be renewed: the next round reads again for a new credential, whatever the digest says. */
    private boolean reread;

    /** A lease of the latest values: its end (ms, null when unknown), when it's next renewed, failures in a row. */
    private static final class Due {
        Long end;
        long at;
        int failures;
    }

    Watch(RollSecrets client, String env, WatchOptions o) {
        this.client = client;
        this.env = env;
        this.o = o;
        this.thread = new Thread(this::run, "roll-secrets-watch-" + env);
        thread.setDaemon(true);
    }

    void start() {
        thread.start();
    }

    /** Whether the watch is still running. */
    public boolean running() {
        return thread.isAlive() && !stopped;
    }

    /** The watch whose thread this is, so its requests go through {@link #start}. */
    private static final ThreadLocal<Watch> CURRENT = new ThreadLocal<>();
    /** The request in flight, which {@link #close()} cancels. */
    private CompletableFuture<?> inflight;

    /**
     * Starts a request: at once on any thread but a watch's; on a watch's, only while it runs
     * (checked under the lock {@link #close()} takes, so none starts once it has begun), and kept
     * so that close cancels it.
     */
    static <T> CompletableFuture<T> start(Supplier<CompletableFuture<T>> request) {
        Watch w = CURRENT.get();
        if (w == null) {
            return request.get();
        }
        synchronized (w.lock) {
            if (w.stopped) {
                throw new RollSecretsException(0, "interrupted", "the watch was stopped");
            }
            CompletableFuture<T> f = request.get();
            w.inflight = f;
            return f;
        }
    }

    /**
     * Stops the watch: no request starts once it has begun, the one in flight (a held long poll)
     * is cancelled, and it waits (5 s at most) for the watch's thread to end; then, with
     * {@link WatchOptions#revokeOnStop}, it revokes the leases the watch handed out.
     */
    @Override
    public void close() {
        synchronized (lock) {
            stopped = true;
            if (inflight != null) {
                inflight.cancel(true);
            }
        }
        thread.interrupt();
        if (Thread.currentThread() != thread) {
            try {
                thread.join(5_000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        if (o.revokeOnStop) {
            Set<String> last;
            synchronized (lock) {
                last = new LinkedHashSet<>(handed);
                handed.clear();
            }
            for (String id : last) {
                try {
                    client.revoke(id);
                } catch (RuntimeException e) {
                    // Stopped: nothing more is called back; the lease ends with its TTL.
                }
            }
        }
    }

    private void fail(RuntimeException e) {
        // A stop's interrupt surfaces as a failed request: it isn't one.
        if (!stopped) {
            o.onError.accept(e);
        }
    }

    /**
     * How long a watch waits after a round that failed ({@code failures} in a row), as
     * {@code @roll/secrets} does: 1 s doubling with each failure, with jitter, never past
     * {@code every}; at least a 429's {@code Retry-After} (at most an hour); and a refused token
     * (401, 403) all of {@code every}, since asking again soon won't change it.
     */
    static long backoffMillis(RuntimeException e, int failures, long every) {
        long d = Math.min(every, 1000L << Math.min(failures - 1, 20));
        long backoff = d / 2 + ThreadLocalRandom.current().nextLong(d / 2 + 1);
        if (e instanceof RollSecretsException r) {
            if (r.status() == 401 || r.status() == 403) {
                return every;
            }
            if (r.status() == 429 && r.retryAfter() != null) {
                return Math.max(Math.min(r.retryAfter().toSeconds(), 3600) * 1000, backoff);
            }
        }
        return backoff;
    }

    private void run() {
        CURRENT.set(this);
        String last = null;
        Map<String, Due> due = new HashMap<>();
        // Rounds that failed in a row: the wait after one grows with them.
        int failures = 0;
        while (!stopped) {
            long next = o.every.toMillis();
            try {
                long asked = System.nanoTime();
                String now;
                boolean changed;
                Values v = null;
                try {
                    // A long poll never outlasts the next renewal.
                    long untilDue = due.values().stream().mapToLong(d -> d.at - System.nanoTime()).min().orElse(WAIT.toNanos());
                    now = client.digestSince(env, o.path, reread ? null : last, Duration.ofNanos(Math.max(1_000_000_000L, Math.min(WAIT.toNanos(), untilDue))));
                    if (stopped) {
                        return;
                    }
                    changed = !now.equals(last) || reread;
                    if (changed) {
                        v = client.load(env, o, held);
                        if (!v.problems().isEmpty()) {
                            // A read that failed: `last` stays, so it's read again after the
                            // backoff, whether or not the digest moves again (it may not when a
                            // link recovers), as `roll run --watch` does.
                            Problem p = v.problems().get(0);
                            throw new RollSecretsException(409, "unresolved", env + " doesn't resolve: " + p.key() + ": " + p.problem());
                        }
                        reread = false;
                    }
                } catch (RuntimeException e) {
                    // Never at once after a failed read: the digest still differs, so that would loop.
                    next = backoffMillis(e, ++failures, o.every.toMillis());
                    throw e;
                }
                failures = 0;
                // At once after a changed or held answer; `every` after an unchanged one that came
                // straight back (a server without long polls).
                if (changed || System.nanoTime() - asked >= 1_000_000_000L) {
                    next = 0;
                }
                if (changed) {
                    String before = last;
                    last = now;
                    Map<String, Due> kept = due;
                    due = new HashMap<>();
                    for (String id : v.leases()) {
                        Due d = kept.get(id);
                        Long end = v.leaseEnds().get(id);
                        Long wait = d == null ? LeaseSchedule.renewIn(end, System.currentTimeMillis(), o.renewEvery.toMillis()) : null;
                        if (d == null && wait != null) {
                            d = new Due();
                            d.end = end;
                            d.at = System.nanoTime() + wait * 1_000_000;
                        }
                        if (d != null) {
                            due.put(id, d);
                        }
                    }
                    Set<String> replaced = new LinkedHashSet<>();
                    synchronized (lock) {
                        if (stopped) {
                            return;
                        }
                        if (o.revokeOnStop) {
                            handed.addAll(v.leases());
                        }
                        try {
                            o.onChange.accept(v);
                        } catch (RuntimeException e) {
                            // Nothing took the first values: they're delivered again next round.
                            if (before == null) {
                                last = null;
                            }
                            throw e;
                        }
                        // Taken: the leases it replaced are no longer in use.
                        for (String id : handed) {
                            if (!v.leases().contains(id)) {
                                replaced.add(id);
                            }
                        }
                        handed.removeAll(replaced);
                    }
                    for (String id : replaced) {
                        try {
                            client.revoke(id);
                        } catch (RuntimeException e) {
                            fail(e);
                        }
                    }
                }
            } catch (RuntimeException e) {
                if (next == 0) {
                    next = o.every.toMillis(); // OnChange threw: not at once
                }
                fail(e);
            }
            if (!renewDue(due)) {
                return;
            }
            if (reread) {
                continue;
            }
            long untilDue = due.values().stream().mapToLong(d -> (d.at - System.nanoTime()) / 1_000_000).min().orElse(next);
            if (next > 0 && untilDue > 0 && !pause(Math.min(next, untilDue))) {
                return;
            }
        }
    }

    /**
     * Renews each lease that's due and schedules it again from what the answer says: a renewal
     * that got no answer, a 429 or a 5xx is tried again after a backoff, well before the lease
     * ends; one that can't be renewed has the next round read again for a new credential; any
     * other refusal leaves it to end when it's due. False once the watch was stopped.
     */
    private boolean renewDue(Map<String, Due> due) {
        for (var it = due.entrySet().iterator(); it.hasNext(); ) {
            var e = it.next();
            Due d = e.getValue();
            if (d.at - System.nanoTime() > 0) {
                continue;
            }
            if (stopped) {
                return false;
            }
            Long wait;
            try {
                Lease l = client.renew(e.getKey(), 0);
                if (l.expiresAt() > 0) {
                    d.end = l.expiresAt();
                }
                d.failures = 0;
                wait = LeaseSchedule.renewIn(d.end, System.currentTimeMillis(), o.renewEvery.toMillis());
            } catch (RuntimeException x) {
                fail(x);
                int status = x instanceof RollSecretsException r ? r.status() : 0;
                Long after = x instanceof RollSecretsException r && r.retryAfter() != null ? Math.min(r.retryAfter().toSeconds(), 3600) * 1000 : null;
                wait = LeaseSchedule.retryable(status) ? LeaseSchedule.retryIn(++d.failures, d.end, System.currentTimeMillis(), after, ThreadLocalRandom.current().nextDouble()) : null;
                reread |= wait == null && LeaseSchedule.rereads(status);
            }
            if (wait == null) {
                it.remove();
            } else {
                d.at = System.nanoTime() + wait * 1_000_000;
            }
        }
        return !stopped;
    }

    /** Sleeps {@code ms}; false when the watch was stopped meanwhile. */
    private boolean pause(long ms) {
        try {
            Thread.sleep(ms);
            return !stopped;
        } catch (InterruptedException e) {
            return false;
        }
    }

    @Override
    public String toString() {
        return "Watch[" + env + (stopped ? ", stopped" : "") + "]";
    }
}
