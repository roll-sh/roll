using System.Collections.Concurrent;
using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Text.Json;

namespace Roll.Secrets.Tests;

public class LeaseTests
{
    private static string Here([CallerFilePath] string path = "") => Path.GetDirectoryName(path)!;

    private static long? Num(JsonElement c, string name) => c.GetProperty(name).ValueKind == JsonValueKind.Number ? c.GetProperty(name).GetInt64() : null;

    /// <summary>The cases <c>roll run --watch</c> and every client check (sdk/testdata/lease-schedule.json).</summary>
    [Fact]
    public void TheRenewalScheduleMatchesEveryClients()
    {
        using var f = JsonDocument.Parse(File.ReadAllText(Path.Combine(Here(), "..", "..", "..", "..", "testdata", "lease-schedule.json")));
        foreach (var c in f.RootElement.GetProperty("renew").EnumerateArray())
        {
            Assert.True(Num(c, "in") == LeaseSchedule.RenewIn(Num(c, "end"), Num(c, "now")!.Value), c.ToString());
        }
        foreach (var c in f.RootElement.GetProperty("retry").EnumerateArray())
        {
            var got = LeaseSchedule.RetryIn(c.GetProperty("failures").GetInt32(), Num(c, "end"), Num(c, "now")!.Value, Num(c, "retry_after"), c.GetProperty("random").GetDouble());
            Assert.True(Num(c, "in") == got, c.ToString());
        }
        foreach (var c in f.RootElement.GetProperty("retryable").EnumerateArray())
        {
            Assert.Equal(c.GetProperty("retry").GetBoolean(), LeaseSchedule.Retryable(c.GetProperty("status").GetInt32()));
            Assert.Equal(c.GetProperty("reread").GetBoolean(), LeaseSchedule.Rereads(c.GetProperty("status").GetInt32()));
        }
    }

    /// <summary>
    /// A lease the answer says ends in 1.5 s is renewed at two thirds of that (not at once, nor
    /// every <c>RenewEvery</c>); with <c>RevokeOnStop</c>, the lease a change replaced is revoked,
    /// and the last one when the watch is disposed.
    /// </summary>
    [Fact]
    public async Task AWatchRenewsBeforeTheEndAndRevokesOnStop()
    {
        int n = 1;
        var renewed = new ConcurrentQueue<long>();
        var revoked = new ConcurrentQueue<string>();
        long Ms() => DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        using var rolld = new FakeRolld(r =>
        {
            string lease = "lse_" + Volatile.Read(ref n);
            if (r.Path.EndsWith("/digest"))
            {
                return new(200, new Dictionary<string, object> { ["digest"] = "d" + Volatile.Read(ref n) });
            }
            if (r.Path.EndsWith("/renew"))
            {
                renewed.Enqueue(Stopwatch.GetTimestamp());
                return new(200, new Dictionary<string, object> { ["id"] = lease, ["environment"] = "production", ["path"] = "/", ["key"] = "API_KEY", ["kind"] = "dynamic", ["issued_at"] = Ms(), ["expires_at"] = Ms() + 600_000 });
            }
            if (r.Method == "DELETE")
            {
                revoked.Enqueue(r.Path[(r.Path.LastIndexOf('/') + 1)..]);
                return new(204);
            }
            if (r.Path.EndsWith("/values"))
            {
                return new(200, new Dictionary<string, object> { ["values"] = new Dictionary<string, string> { ["API_KEY"] = "fake-key-" + lease }, ["problems"] = Array.Empty<object>(), ["leases"] = new[] { lease }, ["lease_ends"] = new Dictionary<string, long> { [lease] = Ms() + 1500 } });
            }
            return FakeRolld.Error(404, "no route");
        });
        using var c = new RollSecretsClient(new RollSecretsOptions { HttpClient = rolld.Client(), Api = FakeRolld.Url, Token = "rlt_fake", Project = "prj_a" }, _ => null);
        var seen = new BlockingCollection<IReadOnlyList<string>>();
        long began = Stopwatch.GetTimestamp();
        var w = c.Watch("production", new WatchOptions { OnChange = v => seen.Add(v.Leases), Every = TimeSpan.FromMilliseconds(20), RenewEvery = TimeSpan.FromMilliseconds(10), RevokeOnStop = true });
        await using (w)
        {
            Assert.True(seen.TryTake(out var first, 5000));
            Assert.Equal(new[] { "lse_1" }, first);
            for (var t = Stopwatch.StartNew(); renewed.IsEmpty && t.ElapsedMilliseconds < 5000;)
            {
                await Task.Delay(5);
            }
            await Task.Delay(100);
            Assert.Single(renewed);
            Assert.True(renewed.TryPeek(out long at) && Stopwatch.GetElapsedTime(began, at) >= TimeSpan.FromMilliseconds(900), "renewed at two thirds of its 1.5 s, not at once");
            Interlocked.Exchange(ref n, 2);
            Assert.True(seen.TryTake(out var second, 5000));
            Assert.Equal(new[] { "lse_2" }, second);
            for (var t = Stopwatch.StartNew(); revoked.IsEmpty && t.ElapsedMilliseconds < 5000;)
            {
                await Task.Delay(5);
            }
            Assert.Equal(new[] { "lse_1" }, revoked.ToArray());
        }
        Assert.Equal(new[] { "lse_1", "lse_2" }, revoked.ToArray());
    }
}
