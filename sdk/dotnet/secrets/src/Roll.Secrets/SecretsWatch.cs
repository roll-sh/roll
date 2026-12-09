using System.Diagnostics;

namespace Roll.Secrets;

/// <summary>What <see cref="RollSecretsClient.Watch(string, WatchOptions)"/> follows and how.</summary>
public sealed class WatchOptions
{
    /// <summary>
    /// Gets the values at the start and again each time they change. Values that don't resolve
    /// never reach it: what's running keeps the previous ones, and they're read again after a
    /// backoff until they resolve. An exception it throws goes to <see cref="OnError"/>.
    /// </summary>
    public required Action<SecretValues> OnChange { get; init; }

    /// <summary>The folder (<c>""</c>, the default, for the root).</summary>
    public string Path { get; init; } = "";

    /// <summary>Resolve as this consumer (<c>app:web</c>) instead of reading: dynamic leases are the consumer's.</summary>
    public string? Consumer { get; init; }

    /// <summary>
    /// How soon to ask again when the server answered at once (one without long polls), and the
    /// longest wait after a failed read (1 s doubling, with jitter, up to this; at least a 429's
    /// <c>Retry-After</c>): the default is 5 s. A long poll is asked again as soon as it answers.
    /// </summary>
    public TimeSpan Every { get; init; } = TimeSpan.FromSeconds(5);

    /// <summary>
    /// How often a lease whose end the answer doesn't say (a server before <c>lease_ends</c>) is
    /// renewed (default 10 minutes), until a renewal says when it ends. A lease whose end is known
    /// is renewed at two thirds of the life it has left, as <c>roll run --watch</c> renews.
    /// </summary>
    public TimeSpan RenewEvery { get; init; } = TimeSpan.FromMinutes(10);

    /// <summary>
    /// Revoke the watch's dynamic credentials' leases when it no longer hands them out: the ones a
    /// change replaced once <see cref="OnChange"/> has taken the new values, and the current ones
    /// when it's disposed (before <c>Dispose</c> returns). Off by default: a lease then ends with
    /// its TTL.
    /// </summary>
    public bool RevokeOnStop { get; init; }

    /// <summary>A check, a fetch, a renewal or an <see cref="OnChange"/> that failed; the watch goes on.</summary>
    public Action<Exception>? OnError { get; init; }
}

/// <summary>
/// A running <see cref="RollSecretsClient.Watch(string, WatchOptions)"/>: a background loop that
/// follows the digest. Disposing it stops it, abandoning a held long poll; nothing is called back
/// once <see cref="Dispose"/> or <see cref="DisposeAsync"/> returns.
/// </summary>
public sealed class SecretsWatch : IDisposable, IAsyncDisposable
{
    /// <summary>A long poll's wait, the server's most.</summary>
    private static readonly TimeSpan Wait = RollSecretsClient.MaxWait;

    private readonly RollSecretsClient _client;
    private readonly string _env;
    private readonly WatchOptions _o;
    private readonly CancellationTokenSource _stop = new();
    private readonly object _lock = new();
    private readonly Task _loop;
    // The last answer and its stamps, so a change reads only what changed (`…/values/delta`).
    private readonly Held _held = new();
    private volatile bool _stopped;
    private int _callbackThread = -1;
    // Leases handed to OnChange and not revoked (RevokeOnStop); under _lock.
    private readonly HashSet<string> _handed = new();

    /// <summary>A lease of the latest values: its end (ms, null when unknown), when it's next renewed (a Stopwatch timestamp), failures in a row.</summary>
    private sealed class Due
    {
        public long? End;
        public long At;
        public int Failures;
    }

    internal SecretsWatch(RollSecretsClient client, string env, WatchOptions o)
    {
        _client = client;
        _env = env;
        _o = o;
        _loop = Task.Run(RunAsync);
    }

    /// <summary>Whether the watch is still running.</summary>
    public bool Running => !_stopped && !_loop.IsCompleted;

    private void Fail(Exception e)
    {
        // A stop's cancellation surfaces as a failed request: it isn't one.
        if (_stopped || _o.OnError is null)
        {
            return;
        }
        try
        {
            _o.OnError(e);
        }
        catch
        {
            // the watch goes on
        }
    }

    /// <summary>
    /// How long a watch waits after a round that failed (<paramref name="failures"/> in a row), as
    /// <c>@roll/secrets</c> does: 1 s doubling with each failure, with jitter, never past
    /// <paramref name="every"/>; at least a 429's <c>Retry-After</c> (at most an hour); and a
    /// refused token (401, 403) all of <paramref name="every"/>, since asking again soon won't
    /// change it. The watch never stops by itself.
    /// </summary>
    internal static TimeSpan Backoff(Exception e, int failures, TimeSpan every)
    {
        var d = TimeSpan.FromSeconds(Math.Min(every.TotalSeconds, Math.Pow(2, Math.Min(failures - 1, 20))));
        var backoff = d / 2 + d / 2 * Random.Shared.NextDouble();
        if (e is RollSecretsException r)
        {
            if (r.Status is 401 or 403)
            {
                return every;
            }
            if (r.Status == 429 && r.RetryAfter is { } after)
            {
                var capped = after < TimeSpan.FromHours(1) ? after : TimeSpan.FromHours(1);
                return capped > backoff ? capped : backoff;
            }
        }
        return backoff;
    }

    private async Task RunAsync()
    {
        var ct = _stop.Token;
        string? last = null;
        var due = new Dictionary<string, Due>();
        long everyMs = (long)_o.RenewEvery.TotalMilliseconds;
        static long NowMs() => DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        TimeSpan UntilDue() => due.Count == 0 ? TimeSpan.MaxValue : Stopwatch.GetElapsedTime(Stopwatch.GetTimestamp(), due.Values.Min(d => d.At));
        // Rounds that failed in a row: the wait after one grows with them.
        int failures = 0;
        // A lease that can't be renewed: the next round reads again for a new credential, whatever
        // the digest says.
        bool reread = false;
        while (!_stopped)
        {
            TimeSpan next = _o.Every;
            try
            {
                long asked = Stopwatch.GetTimestamp();
                string now;
                SecretValues? v = null;
                try
                {
                    // A long poll never outlasts the next renewal.
                    var untilDue = UntilDue();
                    var wait = untilDue < Wait ? (untilDue > TimeSpan.FromSeconds(1) ? untilDue : TimeSpan.FromSeconds(1)) : Wait;
                    now = await _client.DigestSinceAsync(_env, _o.Path, reread ? null : last, wait, ct).ConfigureAwait(false);
                    if (now != last || reread)
                    {
                        v = await _client.LoadAsync(_env, _o, _held, ct).ConfigureAwait(false);
                        if (v.Problems.Count > 0)
                        {
                            // A read that failed: `last` stays, so it's read again after the
                            // backoff, whether or not the digest moves again (it may not when a
                            // link recovers), as `roll run --watch` does.
                            var p = v.Problems[0];
                            throw new RollSecretsException(409, "unresolved", $"{_env} doesn't resolve: {p.Key}: {p.Description}");
                        }
                        reread = false;
                    }
                }
                catch (Exception e) when (e is not OperationCanceledException || !_stopped)
                {
                    // Never at once after a failed read: the digest still differs, so that would loop.
                    next = Backoff(e, ++failures, _o.Every);
                    throw;
                }
                failures = 0;
                bool changed = now != last || v is not null;
                // At once after a changed or held answer; `Every` after an unchanged one that came
                // straight back (a server without long polls).
                if (changed || Stopwatch.GetElapsedTime(asked) >= TimeSpan.FromSeconds(1))
                {
                    next = TimeSpan.Zero;
                }
                if (v is not null)
                {
                    string? before = last;
                    last = now;
                    var kept = due;
                    due = new Dictionary<string, Due>();
                    foreach (var id in v.Leases)
                    {
                        if (kept.TryGetValue(id, out var d))
                        {
                            due[id] = d;
                            continue;
                        }
                        long? end = v.LeaseEnds.TryGetValue(id, out var at) ? at.ToUnixTimeMilliseconds() : null;
                        if (LeaseSchedule.RenewIn(end, NowMs(), everyMs) is { } first)
                        {
                            due[id] = new Due { End = end, At = Stopwatch.GetTimestamp() + Ticks(TimeSpan.FromMilliseconds(first)) };
                        }
                    }
                    var replaced = new List<string>();
                    lock (_lock)
                    {
                        if (_stopped)
                        {
                            return;
                        }
                        if (_o.RevokeOnStop)
                        {
                            _handed.UnionWith(v.Leases);
                        }
                        _callbackThread = Environment.CurrentManagedThreadId;
                        try
                        {
                            _o.OnChange(v);
                        }
                        catch when (before is null)
                        {
                            last = null; // nothing running yet: try again next round
                            throw;
                        }
                        finally
                        {
                            _callbackThread = -1;
                        }
                        // Taken: the leases it replaced are no longer in use.
                        replaced.AddRange(_handed.Where(id => !v.Leases.Contains(id)));
                        _handed.ExceptWith(replaced);
                    }
                    foreach (var id in replaced)
                    {
                        try
                        {
                            await _client.RevokeAsync(id, ct).ConfigureAwait(false);
                        }
                        catch (Exception e) when (e is not OperationCanceledException || !_stopped)
                        {
                            Fail(e);
                        }
                    }
                }
            }
            catch (OperationCanceledException) when (_stopped)
            {
                return;
            }
            catch (Exception e)
            {
                if (next == TimeSpan.Zero)
                {
                    next = _o.Every; // OnChange threw: not at once
                }
                Fail(e);
            }
            // Each lease that's due, scheduled again from what the answer says: a renewal that got
            // no answer, a 429 or a 5xx is tried again after a backoff, well before the lease
            // ends; one that can't be renewed has the next round read again for a new credential;
            // any other refusal leaves it to end when it's due.
            foreach (var (id, d) in due.ToArray())
            {
                if (d.At > Stopwatch.GetTimestamp())
                {
                    continue;
                }
                if (_stopped)
                {
                    return;
                }
                long? wait;
                try
                {
                    var l = await _client.RenewAsync(id, 0, ct).ConfigureAwait(false);
                    d.End = l.ExpiresAt.ToUnixTimeMilliseconds() > 0 ? l.ExpiresAt.ToUnixTimeMilliseconds() : d.End;
                    d.Failures = 0;
                    wait = LeaseSchedule.RenewIn(d.End, NowMs(), everyMs);
                }
                catch (OperationCanceledException) when (_stopped)
                {
                    return;
                }
                catch (Exception e)
                {
                    Fail(e);
                    var r = e as RollSecretsException;
                    long? after = r?.RetryAfter is { } ra ? (long)Math.Min(ra.TotalSeconds, 3600) * 1000 : null;
                    wait = LeaseSchedule.Retryable(r?.Status ?? 0) ? LeaseSchedule.RetryIn(++d.Failures, d.End, NowMs(), after, Random.Shared.NextDouble()) : null;
                    reread |= wait is null && LeaseSchedule.Rereads(r?.Status ?? 0);
                }
                if (wait is { } w)
                {
                    d.At = Stopwatch.GetTimestamp() + Ticks(TimeSpan.FromMilliseconds(w));
                }
                else
                {
                    due.Remove(id);
                }
            }
            if (next > TimeSpan.Zero && !reread)
            {
                var untilRenew = UntilDue();
                var pause = untilRenew < next ? untilRenew : next;
                try
                {
                    await Task.Delay(pause > TimeSpan.FromMilliseconds(1) ? pause : TimeSpan.FromMilliseconds(1), ct).ConfigureAwait(false);
                }
                catch (OperationCanceledException)
                {
                    return;
                }
            }
        }
    }

    private static long Ticks(TimeSpan t) => (long)(t.TotalSeconds * Stopwatch.Frequency);

    /// <summary>Stops the watch: no callback runs once it returns (but from inside one, which ends).</summary>
    private bool Stop()
    {
        lock (_lock)
        {
            // From inside OnChange the lock is already ours: the loop ends once the callback returns.
            _stopped = true;
        }
        _stop.Cancel();
        return _callbackThread != Environment.CurrentManagedThreadId;
    }

    /// <summary>Stops the watch and waits (up to 5 s) for its loop to end, then revokes its leases with <see cref="WatchOptions.RevokeOnStop"/>.</summary>
    public void Dispose()
    {
        if (Stop())
        {
            try
            {
                _loop.Wait(TimeSpan.FromSeconds(5));
            }
            catch (AggregateException)
            {
                // it ended
            }
        }
        RevokeHandedAsync().GetAwaiter().GetResult();
    }

    /// <summary>Stops the watch and waits for its loop to end, then revokes its leases with <see cref="WatchOptions.RevokeOnStop"/>.</summary>
    public async ValueTask DisposeAsync()
    {
        if (Stop())
        {
            try
            {
                await _loop.WaitAsync(TimeSpan.FromSeconds(5)).ConfigureAwait(false);
            }
            catch (TimeoutException)
            {
                // it's stopped: nothing more is called back
            }
        }
        await RevokeHandedAsync().ConfigureAwait(false);
    }

    /// <summary>Revokes the leases the watch handed out (RevokeOnStop), best effort: each ends with its TTL otherwise.</summary>
    private async Task RevokeHandedAsync()
    {
        string[] last;
        lock (_lock)
        {
            last = _handed.ToArray();
            _handed.Clear();
        }
        using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        foreach (var id in last)
        {
            try
            {
                await _client.RevokeAsync(id, cts.Token).ConfigureAwait(false);
            }
            catch (Exception)
            {
                // stopped: nothing more is called back
            }
        }
    }

    /// <summary>Names the environment only.</summary>
    public override string ToString() => $"SecretsWatch {{ {_env}{(_stopped ? ", stopped" : "")} }}";
}
