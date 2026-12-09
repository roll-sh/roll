namespace Roll.Secrets;

/// <summary>
/// When a watch renews a dynamic credential's lease (docs/secrets.md, "Renewing leases"), as
/// <c>roll run --watch</c> and the other clients do; sdk/testdata/lease-schedule.json holds the
/// cases every one of them checks. Times are ms; a null end is one the answer didn't say (a server
/// before <c>lease_ends</c>).
/// </summary>
internal static class LeaseSchedule
{
    internal const long RenewEveryMs = 600_000;

    /// <summary>
    /// The wait before renewing a lease that ends at <paramref name="end"/>, from
    /// <paramref name="now"/>: two thirds of the life it has left (as Vault Agent's), at least a
    /// second; null once it has ended. Without an end, <paramref name="every"/>.
    /// </summary>
    internal static long? RenewIn(long? end, long now, long every = RenewEveryMs)
    {
        if (end is not { } e)
        {
            return every;
        }
        if (e <= now)
        {
            return null;
        }
        return Math.Max(1000, (e - now) * 2 / 3);
    }

    /// <summary>
    /// The wait before trying a renewal again after <paramref name="failures"/> in a row: 1 s
    /// doubling up to a minute, with jitter (<paramref name="random"/> in [0, 1): between half and
    /// all of it), at least a 429's Retry-After (<paramref name="retryAfter"/>, ms), and never past
    /// half the life left, so a lease is tried several times before it ends; null once it has ended.
    /// </summary>
    internal static long? RetryIn(int failures, long? end, long now, long? retryAfter, double random)
    {
        double d = Math.Min(60_000.0, 1000.0 * (1L << Math.Min(Math.Max(failures - 1, 0), 20)));
        long wait = (long)Math.Floor(d / 2 + random * d / 2);
        if (retryAfter is { } after)
        {
            wait = Math.Max(wait, after);
        }
        if (end is not { } e)
        {
            return wait;
        }
        if (e <= now)
        {
            return null;
        }
        return Math.Min(wait, Math.Max(1000, (e - now) / 2));
    }

    /// <summary>
    /// Whether a renewal that failed with <paramref name="status"/> (0: no answer) is tried again:
    /// no answer, a 429 or a 5xx. Any other refusal won't change by asking again (the lease ended,
    /// can't live longer, or isn't the caller's to renew): it ends when it's due.
    /// </summary>
    internal static bool Retryable(int status) => status == 0 || status == 429 || status >= 500;

    /// <summary>
    /// Whether a renewal refused with <paramref name="status"/> means the lease can't be renewed but
    /// a new read can issue another credential: a 400 (GitHub App tokens, cloud access tokens and
    /// AWS sessions don't renew) or a 409 (it has ended, or would outlive its 30 days). The watch
    /// then reads its folder again, at the renewal's time, well before the lease ends.
    /// </summary>
    internal static bool Rereads(int status) => status == 400 || status == 409;
}
