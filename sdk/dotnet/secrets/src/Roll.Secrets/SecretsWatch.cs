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

    /// <summary>How often the latest values' dynamic leases are renewed (default 10 minutes).</summary>
    public TimeSpan RenewEvery { get; init; } = TimeSpan.FromMinutes(10);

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
        IReadOnlyList<string> leases = Array.Empty<string>();
        long renewAt = Stopwatch.GetTimestamp() + Ticks(_o.RenewEvery);
        // Rounds that failed in a row: the wait after one grows with them.
        int failures = 0;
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
                    now = await _client.DigestSinceAsync(_env, _o.Path, last, Wait, ct).ConfigureAwait(false);
                    if (now != last)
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
                    }
                }
                catch (Exception e) when (e is not OperationCanceledException || !_stopped)
                {
                    // Never at once after a failed read: the digest still differs, so that would loop.
                    next = Backoff(e, ++failures, _o.Every);
                    throw;
                }
                failures = 0;
                bool changed = now != last;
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
                    leases = v.Leases;
                    lock (_lock)
                    {
                        if (_stopped)
                        {
                            return;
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
            if (Stopwatch.GetTimestamp() - renewAt >= 0)
            {
                renewAt = Stopwatch.GetTimestamp() + Ticks(_o.RenewEvery);
                foreach (var l in leases)
                {
                    if (_stopped)
                    {
                        return;
                    }
                    try
                    {
                        await _client.RenewAsync(l, 0, ct).ConfigureAwait(false);
                    }
                    catch (OperationCanceledException) when (_stopped)
                    {
                        return;
                    }
                    catch (Exception e)
                    {
                        Fail(e);
                    }
                }
            }
            if (next > TimeSpan.Zero)
            {
                var untilRenew = Stopwatch.GetElapsedTime(Stopwatch.GetTimestamp(), renewAt);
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

    /// <summary>Stops the watch and waits (up to 5 s) for its loop to end.</summary>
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
    }

    /// <summary>Stops the watch and waits for its loop to end.</summary>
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
    }

    /// <summary>Names the environment only.</summary>
    public override string ToString() => $"SecretsWatch {{ {_env}{(_stopped ? ", stopped" : "")} }}";
}
