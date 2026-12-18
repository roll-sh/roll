using System.Collections.Concurrent;
using System.Diagnostics;
using Microsoft.Extensions.Configuration;
using Roll.Secrets.Configuration;

namespace Roll.Secrets.Tests;

public class ClientTests
{
    private const string Env = "/v1/secrets/projects/prj_a/environments/production";

    private static RollSecretsClient Client(FakeRolld rolld, Action<RollSecretsOptions>? set = null, Dictionary<string, string>? env = null)
    {
        var o = new RollSecretsOptions { HttpClient = rolld.Client() };
        set?.Invoke(o);
        return new RollSecretsClient(o, k => env is not null && env.TryGetValue(k, out var v) ? v : null);
    }

    private static async Task<T> Next<T>(BlockingCollection<T> q, int ms = 5000) =>
        await Task.Run(() => q.TryTake(out var v, ms) ? v : throw new TimeoutException("nothing arrived"));

    /// <summary>No answer is a RollSecretsException (status 0, io) that never names the token.</summary>
    [Fact]
    public async Task NoAnswerIsARollSecretsExceptionNeverNamingTheToken()
    {
        // Nothing listens on port 1: the connection is refused at once.
        using var c = new RollSecretsClient(new RollSecretsOptions { Api = "http://127.0.0.1:1", Token = "rlt_fake_token", Project = "prj_a", Retries = 0 }, _ => null);
        var e = await Assert.ThrowsAsync<RollSecretsException>(() => c.ValuesAsync("staging"));
        Assert.Equal((0, "io"), (e.Status, e.Code));
        Assert.DoesNotContain("rlt_fake_token", e.Message);
        Assert.Equal("config", Assert.Throws<RollSecretsException>(() => new RollSecretsClient(new RollSecretsOptions { Api = "http://api.roll.example", Token = "rlt_fake", InsecureHttp = false }, _ => null)).Code);
    }

    /// <summary>A login answered 307 is an error, and where it points gets nothing.</summary>
    [Fact]
    public async Task ALoginAnswered307IsAnErrorAndWhereItPointsGetsNothing()
    {
        static System.Net.HttpListener Listen(Action<System.Net.HttpListenerContext> answer)
        {
            var probe = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0);
            probe.Start();
            int port = ((System.Net.IPEndPoint)probe.LocalEndpoint).Port;
            probe.Stop();
            var l = new System.Net.HttpListener();
            l.Prefixes.Add($"http://127.0.0.1:{port}/");
            l.Start();
            _ = Task.Run(async () =>
            {
                while (l.IsListening)
                {
                    try
                    {
                        var x = await l.GetContextAsync();
                        answer(x);
                        x.Response.Close();
                    }
                    catch (Exception) when (!l.IsListening)
                    {
                        return;
                    }
                }
            });
            return l;
        }
        int reached = 0;
        using var elsewhere = Listen(x => { Interlocked.Increment(ref reached); x.Response.StatusCode = 200; });
        var elsewhereUrl = elsewhere.Prefixes.Single().TrimEnd('/');
        using var api = Listen(x =>
        {
            x.Response.StatusCode = 307;
            x.Response.Headers["Location"] = elsewhereUrl + x.Request.Url!.AbsolutePath;
            var b = System.Text.Encoding.UTF8.GetBytes("fake-s3cr3t body");
            x.Response.OutputStream.Write(b);
        });
        var apiUrl = api.Prefixes.Single().TrimEnd('/');

        var e = await Assert.ThrowsAsync<RollSecretsException>(() => RollSecretsClient.LoginWithIdentityAsync(apiUrl, "idn_fake", _ => Task.FromResult("fake-oidc")));
        Assert.Equal((307, "redirect"), (e.Status, e.Code));
        Assert.Contains("never followed", e.Message);
        Assert.DoesNotContain("s3cr3t", e.Message);
        Assert.Equal(0, reached);

        // A caller's HttpClient that follows redirects: what it got from elsewhere is never read.
        using var follows = new HttpClient();
        using var c = new RollSecretsClient(new RollSecretsOptions { Api = apiUrl, Token = "rlt_fake", Project = "prj_a", HttpClient = follows, Retries = 0 }, _ => null);
        Assert.Equal("redirect", (await Assert.ThrowsAsync<RollSecretsException>(() => c.ValuesAsync("staging"))).Code);
        int before = reached;

        // A caller's handler that would follow them, behind one of their own: the client turns that
        // off, so nothing goes where the redirect points.
        using var sockets = new SocketsHttpHandler { AllowAutoRedirect = true };
        using var theirs = new RollSecretsClient(new RollSecretsOptions { Api = apiUrl, Token = "rlt_fake", Project = "prj_a", Handler = new Passing(sockets), Retries = 0 }, _ => null);
        var h = await Assert.ThrowsAsync<RollSecretsException>(() => theirs.ValuesAsync("staging"));
        Assert.Equal((307, "redirect"), (h.Status, h.Code));
        Assert.Equal(before, reached);
        Assert.False(sockets.AllowAutoRedirect);
    }

    /// <summary>A caller's own handler in front of the one that sends.</summary>
    private sealed class Passing(HttpMessageHandler inner) : DelegatingHandler(inner);

    /// <summary>
    /// A workload identity's login, a sealed resolve, a watch whose long poll brings a change at
    /// once, and a refused roll token that the client replaces with a new login.
    /// </summary>
    [Fact]
    public async Task AWorkloadLogsInReadsSealedValuesAndWatchesForChanges()
    {
        var state = new Changing<(string Digest, string Value, string Token)>(("d1", "one", "rlt_fake_workload"));
        int logins = 0;
        long version = 1; // the sealed box's v
        using var rolld = new FakeRolld(async (r, ct) =>
        {
            if (r.Path == "/v1/secrets/login")
            {
                var b = r.Json();
                if (b.GetProperty("identity").GetString() != "idn_ci" || b.GetProperty("token").GetString() != "the-oidc-token")
                {
                    return FakeRolld.Error(401, "no identity idn_ci takes this token", "unauthorized");
                }
                Interlocked.Increment(ref logins);
                return new(200, new Dictionary<string, object> { ["token"] = state.Value.Token, ["project"] = "prj_a", ["expires_at"] = DateTimeOffset.UtcNow.AddHours(1).ToUnixTimeMilliseconds() });
            }
            if (r.Header("Authorization") != "Bearer " + state.Value.Token)
            {
                return FakeRolld.Error(401, "unauthorized");
            }
            switch (r.Path)
            {
                case Env + "/digest":
                    var since = r.Query.GetValueOrDefault("since");
                    var wait = TimeSpan.FromSeconds(int.Parse(r.Query.GetValueOrDefault("wait", "0")));
                    // A long poll: held until the digest moves or the wait runs out.
                    var s = await state.WaitWhileAsync(x => since is not null && x.Digest == since, wait, ct);
                    return new(200, new Dictionary<string, string> { ["digest"] = s.Digest });
                case Env + "/values":
                    return new(200, FakeRolld.Values(new() { ["A"] = state.Value.Value }));
                case Env + "/resolve":
                    var body = r.Json();
                    using (var k = SealTests.Vector())
                    {
                        if (body.GetProperty("consumer").GetString() != "app:web" || body.GetProperty("seal_to").GetString() != k.PublicKey || body.GetProperty("seal_version").GetInt32() != 2)
                        {
                            return FakeRolld.Error(400, "bad resolve");
                        }
                    }
                    var box = SealTests.VectorBox;
                    return new(200, new Dictionary<string, object>
                    {
                        ["sealed"] = new Dictionary<string, object> { ["v"] = Interlocked.Read(ref version), ["epk"] = box.Epk, ["nonce"] = box.Nonce, ["ct"] = box.Ct },
                        ["context"] = SealTests.VectorContext,
                        ["problems"] = Array.Empty<object>(),
                        ["leases"] = Array.Empty<string>(),
                        ["dynamic"] = Array.Empty<string>(),
                        ["linked"] = new[] { "DB_URL" },
                    });
                case "/v1/secrets/projects/prj_a/environments/staging/resolve":
                    // Something in between answers staging's resolve with production's box.
                    return new(200, new Dictionary<string, object>
                    {
                        ["sealed"] = new Dictionary<string, object> { ["v"] = 1, ["epk"] = SealTests.VectorBox.Epk, ["nonce"] = SealTests.VectorBox.Nonce, ["ct"] = SealTests.VectorBox.Ct },
                        ["context"] = SealTests.VectorContext,
                        ["problems"] = Array.Empty<object>(),
                        ["leases"] = Array.Empty<string>(),
                        ["dynamic"] = Array.Empty<string>(),
                        ["linked"] = Array.Empty<string>(),
                    });
                default:
                    return FakeRolld.Error(404, "not found");
            }
        });

        var env = new Dictionary<string, string> { ["ROLL_API_URL"] = FakeRolld.Url, ["ROLL_IDENTITY"] = "idn_ci", ["ROLL_OIDC_TOKEN"] = "wrong" };
        var refused = await Assert.ThrowsAsync<RollSecretsException>(() => Client(rolld, env: env).ValuesAsync("production"));
        Assert.Equal(401, refused.Status);
        Assert.Equal("unauthorized", refused.Code);

        env["ROLL_OIDC_TOKEN"] = "the-oidc-token";
        using var c = Client(rolld, env: env);
        using (var key = SealTests.Vector())
        {
            var sealedValues = await c.ResolveSealedAsync("production", "", "app:web", key);
            Assert.Equal("postgres://db/shop", sealedValues["DB_URL"]);
            Assert.Equal(new[] { "DB_URL" }, sealedValues.Linked);
            var other = await Assert.ThrowsAsync<RollSecretsException>(() => c.ResolveSealedAsync("staging", "", "app:web", key));
            Assert.Equal("sealed_context", other.Code);
            // A version is compared whole: 4294967297 isn't 1.
            Interlocked.Exchange(ref version, 4294967297);
            await Assert.ThrowsAsync<RollSecretsException>(() => c.ResolveSealedAsync("production", "", "app:web", key));
        }

        var seen = new BlockingCollection<string>();
        var errors = new ConcurrentQueue<Exception>();
        // `Every` is long: only the long poll can bring a change in time.
        await using (var w = c.Watch("production", new WatchOptions { OnChange = v => seen.Add(v["A"]), Every = TimeSpan.FromSeconds(30), OnError = errors.Enqueue }))
        {
            Assert.Equal("one", await Next(seen));
            await Task.Delay(100); // the long poll is held now
            var changed = Stopwatch.StartNew();
            state.Set(("d2", "two", state.Value.Token));
            Assert.Equal("two", await Next(seen));
            Assert.True(changed.Elapsed < TimeSpan.FromSeconds(5), $"the long poll answered as the digest moved, not after Every: {changed.Elapsed}");

            // The roll token stops working (revoked, ended): the client logs in again and keeps watching.
            state.Set(("d3", "three", "rlt_fake_workload2"));
            Assert.Equal("three", await Next(seen));
            Assert.Equal(2, logins);
            Assert.False(seen.TryTake(out _, 200), "an unchanged digest delivered again");
            Assert.True(w.Running);
        }
        // Stopped: a change reaches nobody.
        state.Set(("d4", "four", state.Value.Token));
        Assert.False(seen.TryTake(out _, 300));
    }

    /// <summary>A server without long polls answers at once: the watch asks again every `Every`, never spinning.</summary>
    [Fact]
    public async Task AWatchPollsAServerThatAnswersAtOnce()
    {
        int digest = 1, digests = 0, broken = 0;
        using var rolld = new FakeRolld(r =>
        {
            if (r.Path == Env + "/digest")
            {
                Interlocked.Increment(ref digests);
                return new(200, new Dictionary<string, string> { ["digest"] = "d" + Volatile.Read(ref digest) });
            }
            if (r.Path == Env + "/values")
            {
                // Once broken (a link down for a moment): the next read resolves, the digest unchanged.
                return Interlocked.Exchange(ref broken, 0) == 1
                    ? new(200, FakeRolld.Values(new(), problems: new object[] { new Dictionary<string, string> { ["key"] = "A", ["problem"] = "the link didn't answer" } }))
                    : new(200, FakeRolld.Values(new() { ["A"] = "v" + Volatile.Read(ref digest) }));
            }
            return FakeRolld.Error(404, "not found");
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; });
        var seen = new BlockingCollection<string>();
        var errors = new BlockingCollection<Exception>();
        int thrown = 0;
        // The app's first OnChange throws: nothing is running yet, so the same values come again.
        void OnChange(SecretValues v)
        {
            if (Interlocked.Exchange(ref thrown, 1) == 0)
            {
                throw new InvalidOperationException("the app's own failure");
            }
            seen.Add(v["A"]);
        }
        using (var w = c.Watch("production", new WatchOptions { OnChange = OnChange, Every = TimeSpan.FromMilliseconds(20), OnError = errors.Add }))
        {
            Assert.IsType<InvalidOperationException>(await Next(errors));
            Assert.Equal("v1", await Next(seen));
            // A change that doesn't resolve keeps what's running, says why, and is read again after
            // a backoff, though the digest doesn't move again.
            Volatile.Write(ref broken, 1);
            Volatile.Write(ref digest, 2);
            var e = Assert.IsType<RollSecretsException>(await Next(errors));
            Assert.Equal(409, e.Status);
            Assert.Equal("unresolved", e.Code);
            Assert.Equal("v2", await Next(seen));
            int before = Volatile.Read(ref digests);
            await Task.Delay(300);
            int asked = Volatile.Read(ref digests) - before;
            Assert.True(asked >= 2 && asked <= 20, $"paced by Every, not spinning: {asked} in 300 ms");
            Assert.True(w.Running);
        }
        lock (rolld.Seen)
        {
            Assert.Contains(rolld.Seen, s => s.Contains("since=d1&wait=25"));
        }
    }

    /// <summary>
    /// A watch whose values read fails after the digest moved waits before asking again (here a
    /// 429's Retry-After), rather than going digest, values, failure as fast as the round trip allows.
    /// </summary>
    [Fact]
    public async Task AWatchWaitsAfterAFailedRead()
    {
        int digest = 1, limited = 0;
        long refused = 0, lastRead = 0; // Stopwatch timestamps: the first 429, the latest values read
        var digests = new ConcurrentQueue<long>();
        using var rolld = new FakeRolld(r =>
        {
            if (r.Path == Env + "/digest")
            {
                digests.Enqueue(Stopwatch.GetTimestamp());
                return new(200, new Dictionary<string, string> { ["digest"] = "d" + Volatile.Read(ref digest) });
            }
            if (r.Path.StartsWith(Env + "/values", StringComparison.Ordinal))
            {
                Interlocked.Exchange(ref lastRead, Stopwatch.GetTimestamp());
                if (Volatile.Read(ref limited) == 1)
                {
                    Interlocked.CompareExchange(ref refused, Stopwatch.GetTimestamp(), 0);
                    return new(429, new Dictionary<string, string> { ["error"] = "too many reads", ["code"] = "rate_limited" }, new() { ["Retry-After"] = "1" });
                }
                return new(200, FakeRolld.Values(new() { ["A"] = "v" + Volatile.Read(ref digest) }));
            }
            return FakeRolld.Error(404, "not found");
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; });
        var seen = new BlockingCollection<string>();
        var errors = new BlockingCollection<Exception>();
        using (var w = c.Watch("production", new WatchOptions { OnChange = v => seen.Add(v["A"]), Every = TimeSpan.FromMilliseconds(5), OnError = errors.Add }))
        {
            Assert.Equal("v1", await Next(seen));
            Volatile.Write(ref limited, 1);
            Volatile.Write(ref digest, 2);
            var e = Assert.IsType<RollSecretsException>(await Next(errors));
            Assert.Equal(429, e.Status);
            Assert.Equal(TimeSpan.FromSeconds(1), e.RetryAfter);
            await Task.Delay(600);
            // The digest still differs from what the watch holds, but nothing was asked meanwhile.
            Assert.DoesNotContain(digests, t => t > Volatile.Read(ref refused));
            Volatile.Write(ref limited, 0);
            Assert.Equal("v2", await Next(seen));
            var waited = Stopwatch.GetElapsedTime(Volatile.Read(ref refused), Volatile.Read(ref lastRead));
            Assert.True(waited >= TimeSpan.FromMilliseconds(950), $"read again after {waited}");
            Assert.True(w.Running);
        }
    }

    /// <summary>
    /// Values are kept for CacheTtl, revalidated with their digest (a 304 keeps them; here a rolld
    /// without delta reads), and never kept when they hold dynamic credentials or come without an
    /// ETag.
    /// </summary>
    [Fact]
    public async Task ValuesAreCachedAndRevalidatedWithTheirDigest()
    {
        string digest = "d1", value = "1";
        bool etag = true;
        var dynamic = new List<string>();
        var asked = new List<string>();
        using var rolld = new FakeRolld(r =>
        {
            if (r.Path.EndsWith("/values/delta"))
            {
                return FakeRolld.Error(404, "no route");
            }
            var tag = r.Header("If-None-Match");
            lock (asked)
            {
                asked.Add(tag ?? "none");
            }
            Assert.Equal("1", r.Query["digest"]);
            var headers = etag ? new Dictionary<string, string> { ["ETag"] = "\"" + digest + "\"" } : null;
            if (tag == "\"" + digest + "\"")
            {
                return new(304, null, headers);
            }
            return new(200, FakeRolld.Values(new() { ["A"] = value }, dynamic.ToArray()), headers);
        });
        var clock = new FakeClock();
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; o.CacheTtl = TimeSpan.FromSeconds(20); o.TimeProvider = clock; });

        Assert.Equal("1", (await c.ValuesAsync("production"))["A"]);
        Assert.Equal("1", (await c.ValuesAsync("production"))["A"]);
        Assert.Equal(new[] { "none" }, asked); // within the TTL, from memory

        clock.Now += TimeSpan.FromSeconds(25);
        Assert.Equal("1", (await c.ValuesAsync("production"))["A"]);
        Assert.Equal(new[] { "none", "\"d1\"" }, asked); // revalidated: a 304

        clock.Now += TimeSpan.FromSeconds(25);
        (digest, value) = ("d2", "2");
        dynamic.Add("PW");
        Assert.Equal("2", (await c.ValuesAsync("production"))["A"]);
        Assert.Equal("2", (await c.ValuesAsync("production"))["A"]);
        Assert.Equal(4, asked.Count); // a change, then dynamic credentials read every time

        dynamic.Clear();
        etag = false;
        await c.ValuesAsync("production");
        await c.ValuesAsync("production");
        Assert.Equal(6, asked.Count); // nothing to revalidate by: never kept

        // Past CacheSize, the folder read longest ago goes.
        etag = true;
        using var small = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; o.CacheTtl = TimeSpan.FromSeconds(20); o.CacheSize = 1; o.TimeProvider = clock; });
        await small.ValuesAsync("production");
        await small.ValuesAsync("production", "/b");
        await small.ValuesAsync("production", "/b");
        await small.ValuesAsync("production");
        Assert.Equal(9, asked.Count);
    }

    /// <summary>
    /// After a one-key change a watch reads only what changed (<c>…/values/delta</c>: each key's
    /// stamp is its version, the basis fixed) and hands on the whole folder; an older rolld (a 404
    /// on the route) is read in full.
    /// </summary>
    [Fact]
    public async Task AWatchReadsAChangeThroughTheDeltaAndAnOlderRolldInFull()
    {
        var values = new SortedDictionary<string, string> { ["A"] = "1", ["B"] = "2" };
        var versions = new SortedDictionary<string, int> { ["A"] = 1, ["B"] = 1 };
        bool route = true;
        int full = 0;
        var deltas = new List<string>();
        using var rolld = new FakeRolld(r =>
        {
            lock (values)
            {
                string digest = "d" + string.Concat(versions.Select(x => x.Key + x.Value));
                if (r.Path == Env + "/digest")
                {
                    return new(200, new Dictionary<string, string> { ["digest"] = digest });
                }
                if (r.Path == Env + "/values")
                {
                    full++;
                    return new(200, FakeRolld.Values(new(values)));
                }
                if (r.Path == Env + "/values/delta" && route)
                {
                    var claim = r.Json();
                    bool delta = claim.TryGetProperty("basis", out var b) && b.GetString() == "b1";
                    var held = claim.TryGetProperty("stamps", out var st) ? st.EnumerateObject().ToDictionary(p => p.Name, p => p.Value.GetString()) : new();
                    var changed = values.Where(x => !delta || held.GetValueOrDefault(x.Key) != versions[x.Key].ToString()).ToDictionary(x => x.Key, x => x.Value);
                    deltas.Add(string.Join(",", changed.Keys));
                    var a = (Dictionary<string, object>)FakeRolld.Values(changed);
                    a["delta"] = delta;
                    a["digest"] = digest;
                    a["basis"] = "b1";
                    a["removed"] = Array.Empty<string>();
                    a["stamps"] = changed.Keys.ToDictionary(k => k, k => versions[k].ToString());
                    // Every list is the whole folder's, newest: the merge takes them as they come.
                    a["links"] = new[] { new Dictionary<string, string> { ["name"] = "B", ["kind"] = "postgres", ["ref"] = "pg_fake" + versions["B"] } };
                    a["plain"] = new[] { "A" };
                    a["sensitive"] = new[] { "B" };
                    a["followed"] = new[] { new Dictionary<string, string> { ["name"] = "C", ["kind"] = "postgres", ["parent"] = "pg_fake", ["field"] = "url" } };
                    return new(200, a);
                }
                return FakeRolld.Error(404, "not found");
            }
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; });
        var seen = new BlockingCollection<string>();
        SecretValues? last = null;
        string Show(SecretValues v) => string.Join(",", v.Values.OrderBy(x => x.Key).Select(x => x.Key + "=" + x.Value));
        using (var w = c.Watch("production", new WatchOptions { OnChange = v => { last = v; seen.Add(Show(v)); }, Every = TimeSpan.FromMilliseconds(20) }))
        {
            Assert.Equal("A=1,B=2", await Next(seen));
            lock (values)
            {
                (values["B"], versions["B"]) = ("3", 2);
            }
            Assert.Equal("A=1,B=3", await Next(seen));
            Assert.Equal(new LinkedKey("B", "postgres", "pg_fake2"), Assert.Single(last!.Links));
            Assert.Equal(new[] { "A" }, last.Plain);
            Assert.Equal(new[] { "B" }, last.Sensitive);
            Assert.Equal(new FollowedKey("C", "postgres", "pg_fake", "url"), Assert.Single(last.Followed));
            lock (values)
            {
                Assert.Equal(new[] { "A,B", "B" }, deltas); // only B came back, merged into what the watch held
                Assert.Equal(0, full);
                route = false;
                (values["A"], versions["A"]) = ("9", 2);
            }
            Assert.Equal("A=9,B=3", await Next(seen));
            Assert.Equal(1, full); // a 404 reads in full
            Assert.True(w.Running);
        }
    }

    /// <summary>One key, errors with roll's code, and nothing printable that holds a value.</summary>
    [Fact]
    public async Task GetReadsOneKeyAndNothingPrintsAValue()
    {
        const string fake = "fake-value-123";
        using var rolld = new FakeRolld(r => r.Path switch
        {
            "/v1/secrets/whoami" => new(200, new Dictionary<string, string> { ["project"] = "prj_a" }),
            Env + "/secrets/API_KEY/value" when r.Query["path"] == "/svc" => new(200, new Dictionary<string, object> { ["value"] = fake, ["problems"] = Array.Empty<object>() }),
            Env + "/secrets/BROKEN/value" => new(200, new Dictionary<string, object> { ["value"] = "", ["problems"] = new[] { new Dictionary<string, string> { ["key"] = "BROKEN", ["problem"] = "a reference to nothing" } } }),
            Env + "/values" => new(200, FakeRolld.Values(new() { ["API_KEY"] = fake })),
            Env + "/resolve" => new(200, new Dictionary<string, object> { ["sealed"] = new Dictionary<string, object> { ["v"] = 1, ["epk"] = "x", ["nonce"] = "y", ["ct"] = fake } }),
            Env + "/digest" => new(200, null, null),
            "/v1/secrets/projects/prj_a/environments/preview/digest" => FakeRolld.Error(403, "whoever chose this reference can no longer reveal there", "maker_unreachable"),
            "/v1/secrets/projects/prj_a/environments/old/digest" => FakeRolld.Error(410, "the environment old was deleted", "gone"),
            "/v1/secrets/projects/prj_a/environments/proxied/digest" => new(502, new FakeRolld.Raw("<html>bad gateway</html>")),
            _ => FakeRolld.Error(403, "this token can't read production", "forbidden"),
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url + "/"; o.Token = "rlt_fake_token"; });
        Assert.Equal(fake, await c.GetAsync("production", "/svc", "API_KEY"));
        Assert.Equal("prj_a", await c.ProjectIdAsync());

        var unresolved = await Assert.ThrowsAsync<RollSecretsException>(() => c.GetAsync("production", "", "BROKEN"));
        Assert.Equal("unresolved", unresolved.Code);
        var forbidden = await Assert.ThrowsAsync<RollSecretsException>(() => c.DigestAsync("staging"));
        Assert.Equal(403, forbidden.Status);
        Assert.Equal("forbidden", forbidden.Code);
        Assert.Equal("this token can't read production", forbidden.Message);
        foreach (var (env, status, code, message) in new (string, int, string?, string)[]
        {
            ("preview", 403, "maker_unreachable", "whoever chose this reference can no longer reveal there"),
            ("old", 410, "gone", "the environment old was deleted"),
            ("proxied", 502, null, "502 Bad Gateway"), // not JSON: the status says it
        })
        {
            var e = await Assert.ThrowsAsync<RollSecretsException>(() => c.DigestAsync(env));
            Assert.Equal((status, code, message), (e.Status, e.Code, e.Message));
        }
        var empty = await Assert.ThrowsAsync<RollSecretsException>(() => c.DigestAsync("production"));
        Assert.Equal("invalid", empty.Code);
        using var key = SealKey.Generate();
        var unopened = await Assert.ThrowsAsync<RollSecretsException>(() => c.ResolveSealedAsync("production", "", "app:web", key));
        Assert.DoesNotContain(fake, unopened.ToString());

        var v = await c.ValuesAsync("production");
        Assert.Equal(fake, v["API_KEY"]);
        Assert.Equal("Values{keys: [API_KEY], problems: 0, leases: 0}", v.ToString());
        var missing = Assert.Throws<KeyNotFoundException>(() => v["NOPE"]);
        Assert.DoesNotContain(fake, missing.Message);
        Assert.DoesNotContain("rlt_fake_token", c.ToString());
        Assert.DoesNotContain("rlt_fake_token", new RollSecretsOptions { Token = "rlt_fake_token" }.ToString());
        Assert.Throws<NotSupportedException>(() => ((IDictionary<string, string>)v.Values).Add("B", "x"));
    }

    /// <summary>
    /// A key's record, its stored value and its code, an export, and values with references as
    /// written, after a login whose OIDC token comes from a source (asked again when the server
    /// refuses the roll token).
    /// </summary>
    [Fact]
    public async Task AKeysRecordStoredValueAndCodeAfterALoginWithATokenSource()
    {
        int logins = 0, valueReads = 0, exports = 0;
        string current = "rlt_fake_reads";
        static Dictionary<string, object?> Record(string key, int version, string comment, object? link, object source) => new()
        {
            ["key"] = key, ["path"] = "/api", ["type"] = "shared", ["version"] = version, ["comment"] = comment, ["tags"] = Array.Empty<string>(),
            ["link"] = link, ["source"] = source, ["updated_at"] = 1, ["updated_by"] = "rlt_fake", ["expires_at"] = null,
        };
        using var rolld = new FakeRolld(r =>
        {
            if (r.Path == "/v1/secrets/login")
            {
                var b = r.Json();
                if (b.GetProperty("identity").GetString() != "idn_ci" || b.GetProperty("token").GetString() != "fake-oidc")
                {
                    return FakeRolld.Error(401, "no identity idn_ci takes this token");
                }
                logins++;
                return new(200, new Dictionary<string, object> { ["token"] = current, ["project"] = "prj_a", ["expires_at"] = DateTimeOffset.UtcNow.AddHours(1).ToUnixTimeMilliseconds() });
            }
            if (r.Header("Authorization") != "Bearer " + current || r.Query.GetValueOrDefault("path") != "/api")
            {
                return FakeRolld.Error(401, "who");
            }
            switch (r.Path)
            {
                case Env + "/secrets/A":
                    return new(200, Record("A", 3, "made up", null, new Dictionary<string, string> { ["kind"] = "own" }));
                case Env + "/secrets/B":
                    return new(200, Record("B", 1, "", new Dictionary<string, string> { ["kind"] = "postgres", ["ref"] = "pg_fake", ["field"] = "url", ["mode"] = "live" },
                        new Dictionary<string, string> { ["kind"] = "base", ["environment"] = "development" }));
                case Env + "/secrets/A/value":
                    valueReads++;
                    return new(200, new Dictionary<string, object> { ["value"] = r.Query.GetValueOrDefault("resolve") == "false" ? "${development.FAKE_URL}" : "fake-resolved", ["problems"] = Array.Empty<object>() });
                case Env + "/secrets/OTP/totp":
                    return new(200, new Dictionary<string, object> { ["code"] = "000111", ["expires_at"] = 1_700_000_010_000L, ["period"] = 30 });
                case Env + "/values" when r.Query.ContainsKey("format"):
                    exports++;
                    Assert.Equal("dotenv", r.Query["format"]);
                    return new(200, new FakeRolld.Raw("A=fake-resolved\n"));
                case Env + "/values":
                    Assert.Equal("false", r.Query["resolve"]);
                    return new(200, FakeRolld.Values(new() { ["A"] = "${development.FAKE_URL}" }));
                default:
                    return FakeRolld.Error(404, "no secret NOPE in production:/api");
            }
        });

        int sourced = 0;
        using var c = await RollSecretsClient.LoginWithIdentityAsync(FakeRolld.Url, "idn_ci", _ => { sourced++; return Task.FromResult("fake-oidc"); },
            new RollSecretsOptions { HttpClient = rolld.Client(), CacheTtl = TimeSpan.FromHours(1) });
        Assert.Equal((1, 1, "prj_a"), (sourced, logins, await c.ProjectIdAsync())); // the source gives the login its OIDC token

        var a = await c.SecretAsync("production", "/api", "A");
        Assert.Equal((3L, "made up", (string?)null, "own"), (a!.Version, a.Comment, a.LinkKind, a.Source.Kind));
        var b = await c.SecretAsync("production", "/api", "B");
        Assert.Equal(("postgres", "base", "development"), (b!.LinkKind, b.Source.Kind, b.Source.Environment)); // a link shows its kind only
        Assert.Null(await c.SecretAsync("production", "/api", "NOPE"));

        Assert.Equal("${development.FAKE_URL}", await c.StoredValueAsync("production", "/api", "A")); // the reference as written
        await c.StoredValueAsync("production", "/api", "A");
        Assert.Equal(2, valueReads); // never kept, whatever CacheTtl says
        Assert.Equal(404, (await Assert.ThrowsAsync<RollSecretsException>(() => c.StoredValueAsync("production", "/api", "NOPE"))).Status);

        var code = await c.TotpAsync("production", "/api", "OTP");
        Assert.Equal(("000111", 30, 1_700_000_010_000L), (code.Code, code.Period, code.ExpiresAt.ToUnixTimeMilliseconds()));

        var api = new ValuesOptions { Path = "/api" };
        Assert.Equal("${development.FAKE_URL}", (await c.ValuesAsync("production", api with { Resolve = false }))["A"]);
        Assert.Equal("A=fake-resolved\n", await c.ExportAsync("production", "dotenv", api));
        await c.ExportAsync("production", "dotenv", api);
        Assert.Equal(2, exports); // an export is never kept

        // The roll token stops working (revoked, ended): the client logs in again, asking the source anew.
        current = "rlt_fake_reads2";
        Assert.Equal(3, (await c.SecretAsync("production", "/api", "A"))!.Version);
        Assert.Equal((2, 2), (sourced, logins));
    }

    /// <summary>
    /// Values without dynamic credentials are kept; a set and a delete write one key and drop what's
    /// kept; approval_required is an error without the value.
    /// </summary>
    [Fact]
    public async Task SetAndDeleteWriteOneKeyAndDropTheCache()
    {
        var stored = new Dictionary<string, string> { ["A"] = "1" };
        int generation = 0, reads = 0;
        bool protectedEnv = false;
        var writes = new List<string>();
        using var rolld = new FakeRolld(r =>
        {
            if (r.Path == Env + "/values/delta")
            {
                return FakeRolld.Error(404, "no route");
            }
            if (r.Path == Env + "/values")
            {
                reads++;
                // PW is a dynamic link's: dynamic=false leaves it out and names it.
                bool noDynamic = r.Query.GetValueOrDefault("dynamic") == "false";
                var values = new Dictionary<string, string>(stored);
                if (!noDynamic)
                {
                    values["PW"] = "fake-issued";
                }
                var answer = (Dictionary<string, object>)FakeRolld.Values(values, new[] { "PW" });
                answer["leases"] = noDynamic ? Array.Empty<string>() : new[] { "lse_fake" };
                return new(200, answer, new() { ["ETag"] = $"\"g{generation}\"" });
            }
            string key = r.Path[(r.Path.LastIndexOf('/') + 1)..];
            Assert.Equal("/api", r.Query["path"]);
            if (protectedEnv)
            {
                return FakeRolld.Error(409, "production is protected: open a change request", "approval_required");
            }
            var change = new Dictionary<string, object> { ["seq"] = ++generation, ["environment"] = "production", ["path"] = "/api", ["message"] = "", ["by"] = "rlt_fake", ["at"] = 0, ["keys"] = 1, ["kind"] = "write" };
            if (r.Method == "PUT")
            {
                writes.Add(r.Body);
                stored[key] = r.Json().GetProperty("value").GetString()!;
                return new(200, new Dictionary<string, object?> { ["change"] = change, ["secret"] = new Dictionary<string, object> { ["key"] = key, ["version"] = 2 }, ["warnings"] = Array.Empty<string>() });
            }
            return stored.Remove(key)
                ? new(200, new Dictionary<string, object?> { ["change"] = change, ["secret"] = null, ["warnings"] = Array.Empty<string>() })
                : FakeRolld.Error(404, $"no secret {key} in production:/api");
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; o.CacheTtl = TimeSpan.FromHours(1); });
        var noDynamic = new ValuesOptions { Dynamic = false };

        var before = await c.ValuesAsync("production", noDynamic);
        Assert.Equal(("1", (string?)null, "PW", 0), (before["A"], before.Get("PW"), string.Join(",", before.Dynamic), before.Leases.Count));
        await c.ValuesAsync("production", noDynamic);
        Assert.Equal(1, reads); // it holds no credential, so it's kept

        var w = await c.SetAsync("production", "/api", "B", "fake-value-1", comment: "made up");
        Assert.Equal((2L, 1L), (w.Secret!.Version, w.Change!.Seq));
        Assert.Equal(new[] { "{\"value\":\"fake-value-1\",\"link\":null,\"comment\":\"made up\"}" }, writes);
        Assert.Equal("fake-value-1", (await c.ValuesAsync("production", noDynamic))["B"]); // a set drops the cache

        var deleted = await c.DeleteAsync("production", "/api", "B");
        Assert.Equal((true, 2L), (deleted.Deleted, deleted.Change!.Seq));
        Assert.Null((await c.ValuesAsync("production", noDynamic)).Get("B")); // a delete drops the cache
        Assert.Equal(new DeleteResult(false, null), await c.DeleteAsync("production", "/api", "B")); // a missing key is no change

        protectedEnv = true;
        var e = await Assert.ThrowsAsync<RollSecretsException>(() => c.SetAsync("production", "/api", "C", "fake-value-2"));
        Assert.Equal((409, "approval_required"), (e.Status, e.Code));
        Assert.DoesNotContain("fake-value-2", e.ToString()); // the value is in no error
    }

    /// <summary>
    /// Read-your-writes across regions: a write's X-Roll-Seq goes back as X-Roll-Min-Seq on later
    /// reads; a malformed or smaller one never replaces the newest.
    /// </summary>
    [Fact]
    public async Task AWritesSeqIsSentBackOnLaterReads()
    {
        string?[] answers = { "1" + new string('0', 20), "7", "5", null };
        var sent = new List<string?>();
        using var rolld = new FakeRolld(r =>
        {
            int n;
            lock (sent)
            {
                n = sent.Count;
                sent.Add(r.Header("X-Roll-Min-Seq"));
            }
            var headers = n < answers.Length && answers[n] is { } seq ? new Dictionary<string, string> { ["X-Roll-Seq"] = seq } : null;
            return r.Method == "PUT"
                ? new(200, new Dictionary<string, object?> { ["change"] = null, ["secret"] = new Dictionary<string, object> { ["key"] = "A", ["version"] = 1 }, ["warnings"] = Array.Empty<string>() }, headers)
                : new(200, FakeRolld.Values(new()), headers);
        });
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; });
        await c.ValuesAsync("production");
        await c.SetAsync("production", "/api", "A", "fake-value");
        await c.ValuesAsync("production");
        await c.ValuesAsync("production");
        Assert.Equal(new string?[] { null, null, "7", "7" }, sent);
    }

    [Fact]
    public async Task AnAnswerThatIsNotJsonNeverQuotesItself()
    {
        using var rolld = new FakeRolld(_ => new(200, new FakeRolld.Raw("{\"values\":{\"A\":\"fake-value-123\"")));
        using var c = Client(rolld, o => { o.Api = FakeRolld.Url; o.Token = "rlt_fake"; o.Project = "prj_a"; });
        var e = await Assert.ThrowsAsync<RollSecretsException>(() => c.ValuesAsync("production"));
        Assert.Equal("invalid", e.Code);
        Assert.DoesNotContain("fake-value", e.ToString());
    }

    /// <summary>AddRollSecrets: values as configuration (`__` a section), reloaded when the environment changes.</summary>
    [Fact]
    public async Task ConfigurationLoadsValuesAndReloadsOnChange()
    {
        var state = new Changing<(string Digest, string Value)>(("d1", "one"));
        using var rolld = new FakeRolld(async (r, ct) =>
        {
            if (r.Path == Env + "/digest")
            {
                var since = r.Query.GetValueOrDefault("since");
                var s = await state.WaitWhileAsync(x => since is not null && x.Digest == since, TimeSpan.FromSeconds(int.Parse(r.Query.GetValueOrDefault("wait", "0"))), ct);
                return new(200, new Dictionary<string, string> { ["digest"] = s.Digest });
            }
            return new(200, FakeRolld.Values(new() { ["DB__HOST"] = state.Value.Value, ["PLAIN"] = "fake" }));
        });
        var root = new ConfigurationBuilder()
            .AddRollSecrets("production", s =>
            {
                s.Client = new RollSecretsOptions { Api = FakeRolld.Url, Token = "rlt_fake", Project = "prj_a", HttpClient = rolld.Client() };
                s.ReloadOnChange = true;
                s.Every = TimeSpan.FromSeconds(30);
            })
            .Build();
        try
        {
            Assert.Equal("one", root["DB:HOST"]);
            Assert.Equal("one", root.GetSection("db")["host"]);
            Assert.Equal("fake", root["PLAIN"]);

            var reloaded = new TaskCompletionSource();
            using var _ = root.GetReloadToken().RegisterChangeCallback(_ => reloaded.TrySetResult(), null);
            await Task.Delay(100);
            state.Set(("d2", "two"));
            await reloaded.Task.WaitAsync(TimeSpan.FromSeconds(5));
            Assert.Equal("two", root["DB:HOST"]);
        }
        finally
        {
            ((IDisposable)root).Dispose();
        }

        var optional = new ConfigurationBuilder().AddRollSecrets("production", s =>
        {
            s.Client = new RollSecretsOptions { Api = FakeRolld.Url, Token = "rlt_fake", Project = "prj_a", HttpClient = new FakeRolld(_ => FakeRolld.Error(403, "no", "forbidden")).Client() };
            s.Optional = true;
        }).Build();
        Assert.Null(optional["DB:HOST"]);
    }
}
