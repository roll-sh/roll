package sh.roll.secrets;

/**
 * When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as
 * {@code roll run --watch} and the other clients do; sdk/testdata/lease-schedule.json holds the
 * cases every one of them checks. Times are ms; a null end is one the answer didn't say (a server
 * before {@code lease_ends}).
 */
final class LeaseSchedule {
    static final long RENEW_EVERY_MS = 600_000;

    private LeaseSchedule() {
    }

    /**
     * The wait before renewing a lease that ends at {@code end}, from {@code now}: two thirds of
     * the life it has left (as Vault Agent's), at least a second; null once it has ended. Without
     * an end, {@code every}.
     */
    static Long renewIn(Long end, long now, long every) {
        if (end == null) {
            return every;
        }
        if (end <= now) {
            return null;
        }
        return Math.max(1000, (end - now) * 2 / 3);
    }

    /**
     * The wait before trying a renewal again after {@code failures} in a row: 1 s doubling up to a
     * minute, with jitter ({@code random} in [0, 1): between half and all of it), at least a 429's
     * Retry-After ({@code retryAfter}, ms), and never past half the life left, so a lease is tried
     * several times before it ends; null once it has ended.
     */
    static Long retryIn(int failures, Long end, long now, Long retryAfter, double random) {
        double d = Math.min(60_000.0, 1000.0 * (1L << Math.min(Math.max(failures - 1, 0), 20)));
        long wait = (long) Math.floor(d / 2 + random * d / 2);
        if (retryAfter != null) {
            wait = Math.max(wait, retryAfter);
        }
        if (end == null) {
            return wait;
        }
        if (end <= now) {
            return null;
        }
        return Math.min(wait, Math.max(1000, (end - now) / 2));
    }

    /**
     * Whether a renewal that failed with {@code status} (0: no answer) is tried again: no answer, a
     * 429 or a 5xx. Any other refusal won't change by asking again (the lease ended, can't live
     * longer, or isn't the caller's to renew): it ends when it's due.
     */
    static boolean retryable(int status) {
        return status == 0 || status == 429 || status >= 500;
    }

    /**
     * Whether a renewal refused with {@code status} means the lease can't be renewed but a new read
     * can issue another credential: a 400 (GitHub App tokens, cloud access tokens and AWS sessions
     * don't renew) or a 409 (it has ended, or would outlive its 30 days). The watch then reads its
     * folder again, at the renewal's time, well before the lease ends.
     */
    static boolean rereads(int status) {
        return status == 400 || status == 409;
    }
}
