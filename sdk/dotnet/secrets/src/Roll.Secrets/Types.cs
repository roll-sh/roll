using System.Collections.ObjectModel;
using System.Text.Json;

namespace Roll.Secrets;

/// <summary>
/// An answer that wasn't a success: its HTTP status, roll's code (<c>forbidden</c>,
/// <c>unresolved</c>…) and message. It never holds a value. A request that never got an answer
/// has status 0 and code <c>io</c> or <c>timeout</c>; a client set up wrong, 400 and <c>config</c>.
/// </summary>
public class RollSecretsException : Exception
{
    /// <summary>An error with roll's status, code and message.</summary>
    public RollSecretsException(int status, string? code, string message, Exception? inner = null)
        : base(message, inner)
    {
        Status = status;
        Code = code;
    }

    internal RollSecretsException(int status, string? code, string message, TimeSpan? retryAfter)
        : this(status, code, message)
    {
        RetryAfter = retryAfter;
    }

    /// <summary>The HTTP status, or 0 when there was no answer.</summary>
    public int Status { get; }

    /// <summary>roll's code for the error, or null when the answer named none.</summary>
    public string? Code { get; }

    /// <summary>A 429's <c>Retry-After</c>, or null when it gave none in seconds.</summary>
    public TimeSpan? RetryAfter { get; }
}

/// <summary>A key that didn't resolve (a reference to nothing, a cycle, a link that failed).</summary>
public sealed record Problem(string Key, string Description);

/// <summary>A dynamic credential's lease. <see cref="RevokedAt"/> is null while it lives.</summary>
public sealed record Lease(
    string Id,
    string Environment,
    string Path,
    string Key,
    string Kind,
    string? Consumer,
    DateTimeOffset IssuedAt,
    DateTimeOffset ExpiresAt,
    DateTimeOffset? RevokedAt)
{
    internal static Lease Parse(JsonElement o)
    {
        DateTimeOffset At(string name) => DateTimeOffset.FromUnixTimeMilliseconds(Json.Num(o, name));
        DateTimeOffset? revoked = o.TryGetProperty("revoked_at", out var r) && r.ValueKind == JsonValueKind.Number
            ? DateTimeOffset.FromUnixTimeMilliseconds(r.GetInt64())
            : null;
        return new Lease(Json.Str(o, "id") ?? "", Json.Str(o, "environment") ?? "", Json.Str(o, "path") ?? "",
            Json.Str(o, "key") ?? "", Json.Str(o, "kind") ?? "", Json.Str(o, "consumer"), At("issued_at"), At("expires_at"), revoked);
    }
}

/// <summary>A linked key and what it links: the provider's resource kind and the resource. Names only.</summary>
public sealed record LinkedKey(string Name, string Kind, string Ref);

/// <summary>
/// A key linked to a resource the ephemeral environment's preview branched, left out of the values:
/// <see cref="Parent"/> is the resource it follows, <see cref="Field"/> the link's field.
/// </summary>
public sealed record FollowedKey(string Name, string Kind, string Parent, string Field);

/// <summary>
/// An environment's values. Dynamic keys hold a short-lived credential that ends with its lease
/// (<see cref="Leases"/>; <see cref="RollSecretsClient.RenewAsync"/> keeps it); linked keys come
/// from a link to a resource. It can't be changed, and <see cref="ToString"/> names keys, never
/// values.
/// </summary>
public sealed class SecretValues
{
    private SecretValues(IDictionary<string, string> values, SecretValues lists, string digest)
    {
        Values = new ReadOnlyDictionary<string, string>(new Dictionary<string, string>(values));
        Problems = lists.Problems;
        Leases = lists.Leases;
        LeaseEnds = lists.LeaseEnds;
        Dynamic = lists.Dynamic;
        Linked = lists.Linked;
        Links = lists.Links;
        Plain = lists.Plain;
        Withheld = lists.Withheld;
        Sensitive = lists.Sensitive;
        Followed = lists.Followed;
        Digest = digest;
    }

    private SecretValues(JsonElement o, IDictionary<string, string> values)
    {
        Values = new ReadOnlyDictionary<string, string>(new Dictionary<string, string>(values));
        var problems = new List<Problem>();
        var links = new List<LinkedKey>();
        var followed = new List<FollowedKey>();
        foreach (var p in Json.Objects(o, "problems"))
        {
            problems.Add(new Problem(Json.Str(p, "key") ?? "", Json.Str(p, "problem") ?? ""));
        }
        foreach (var l in Json.Objects(o, "links"))
        {
            links.Add(new LinkedKey(Json.Str(l, "name") ?? "", Json.Str(l, "kind") ?? "", Json.Str(l, "ref") ?? ""));
        }
        foreach (var f in Json.Objects(o, "followed"))
        {
            followed.Add(new FollowedKey(Json.Str(f, "name") ?? "", Json.Str(f, "kind") ?? "", Json.Str(f, "parent") ?? "", Json.Str(f, "field") ?? ""));
        }
        Problems = problems.ToArray();
        Leases = Json.Strings(o, "leases").ToArray();
        var ends = new Dictionary<string, DateTimeOffset>();
        if (o.ValueKind == JsonValueKind.Object && o.TryGetProperty("lease_ends", out var e) && e.ValueKind == JsonValueKind.Object)
        {
            foreach (var p in e.EnumerateObject())
            {
                if (p.Value.ValueKind == JsonValueKind.Number && p.Value.TryGetInt64(out long ms))
                {
                    ends[p.Name] = DateTimeOffset.FromUnixTimeMilliseconds(ms);
                }
            }
        }
        LeaseEnds = new ReadOnlyDictionary<string, DateTimeOffset>(ends);
        Dynamic = Json.Strings(o, "dynamic").ToArray();
        Linked = Json.Strings(o, "linked").ToArray();
        Links = links.ToArray();
        Plain = Json.Strings(o, "plain").ToArray();
        Withheld = Json.Strings(o, "withheld").ToArray();
        Sensitive = Json.Strings(o, "sensitive").ToArray();
        Followed = followed.ToArray();
        Digest = Json.Str(o, "digest") ?? "";
    }

    /// <summary>
    /// These values with <paramref name="values"/> in place of their own, read against
    /// <paramref name="digest"/>; every list stays this answer's (a delta's lists are the whole folder's).
    /// </summary>
    internal SecretValues With(IDictionary<string, string> values, string digest) => new(values, this, digest);

    /// <summary>An answer's values, or <paramref name="plain"/> in place of its <c>values</c> (a sealed resolve's, opened).</summary>
    internal static SecretValues Parse(JsonElement o, IDictionary<string, string>? plain = null) =>
        new(o, plain ?? (o.ValueKind == JsonValueKind.Object && o.TryGetProperty("values", out var v) ? Json.StringMap(v) : new Dictionary<string, string>()));

    /// <summary>Every key's value.</summary>
    public IReadOnlyDictionary<string, string> Values { get; }

    /// <summary>One key's value; throws <see cref="KeyNotFoundException"/> (naming the key) when there's none.</summary>
    public string this[string key] => Values.TryGetValue(key, out var v) ? v : throw new KeyNotFoundException($"no key {key}");

    /// <summary>One key's value, or null when there's none.</summary>
    public string? Get(string key) => Values.TryGetValue(key, out var v) ? v : null;

    /// <summary>Keys that didn't resolve.</summary>
    public IReadOnlyList<Problem> Problems { get; }

    /// <summary>The leases of the dynamic credentials issued for this answer.</summary>
    public IReadOnlyList<string> Leases { get; }

    /// <summary>
    /// When each of <see cref="Leases"/> ends, as the lease list's <c>expires_at</c>; empty from a
    /// server before it.
    /// </summary>
    public IReadOnlyDictionary<string, DateTimeOffset> LeaseEnds { get; }

    /// <summary>
    /// Keys that hold a dynamic credential. A read with <see cref="ValuesOptions.Dynamic"/> false
    /// leaves them out of <see cref="Values"/> and names them here, with no lease.
    /// </summary>
    public IReadOnlyList<string> Dynamic { get; }

    /// <summary>Keys that come from a link to a resource.</summary>
    public IReadOnlyList<string> Linked { get; }

    /// <summary>
    /// Each of <see cref="Linked"/>'s keys with what it links: the provider's resource kind and the
    /// resource (names only), so a consumer that brings some resources of its own can leave out only
    /// the keys that reach those.
    /// </summary>
    public IReadOnlyList<LinkedKey> Links { get; }

    /// <summary>
    /// Of <see cref="Linked"/>, keys whose link field isn't a credential (a host, a port): logs may
    /// show them. Every other value is a secret.
    /// </summary>
    public IReadOnlyList<string> Plain { get; }

    /// <summary>Sensitive keys left out: only roll's runtimes and syncs read them.</summary>
    public IReadOnlyList<string> Withheld { get; }

    /// <summary>Sensitive keys included (a runtime's read): never to be shown.</summary>
    public IReadOnlyList<string> Sensitive { get; }

    /// <summary>Keys linked to what the ephemeral environment's preview branched, left out of <see cref="Values"/>.</summary>
    public IReadOnlyList<FollowedKey> Followed { get; }

    /// <summary>
    /// The folder's digest the values were read against, when the read asked for it (a cached or
    /// delta read does); <c>""</c> otherwise.
    /// </summary>
    public string Digest { get; }

    /// <summary>
    /// Names keys, never values, as every client's <c>Values{keys: […], problems: n, leases: n}</c>:
    /// lease ids are counted, not printed (they're the handle for renew and revoke).
    /// </summary>
    public override string ToString() =>
        $"Values{{keys: [{string.Join(", ", Values.Keys.Order(StringComparer.Ordinal))}], problems: {Problems.Count}, leases: {Leases.Count}}}";
}

/// <summary>
/// Where a key is set, as a folder sees it: <c>own</c>, <c>base</c> (the environment's base,
/// <see cref="Environment"/>) or <c>import</c> (an imported folder: <see cref="Environment"/> and
/// <see cref="Path"/>, and <see cref="Project"/> when another project shares it).
/// </summary>
public sealed record SecretSource(string Kind, string? Environment, string? Path, string? Project)
{
    internal static SecretSource Parse(JsonElement o) =>
        new(Json.Str(o, "kind") ?? "own", Json.Str(o, "environment"), Json.Str(o, "path"), Json.Str(o, "project"));
}

/// <summary>
/// One key's record as a folder sees it, never its value (<see cref="RollSecretsClient.SecretAsync"/>).
/// <see cref="LinkKind"/> is the kind of the link the value comes from (<c>postgres</c>,
/// <c>github</c>…), null for a value stored in roll; <see cref="Source"/> says where it's set.
/// </summary>
public sealed record SecretInfo(
    string Key,
    string Path,
    string Type,
    long Version,
    string Comment,
    IReadOnlyList<string> Tags,
    SecretSource Source,
    DateTimeOffset UpdatedAt,
    string UpdatedBy,
    DateTimeOffset? ExpiresAt,
    string? LinkKind)
{
    internal static SecretInfo Parse(JsonElement o)
    {
        string? link = o.TryGetProperty("link", out var l) ? Json.Str(l, "kind") : null;
        var source = o.TryGetProperty("source", out var s) && s.ValueKind == JsonValueKind.Object ? SecretSource.Parse(s) : new SecretSource("own", null, null, null);
        return new SecretInfo(Json.Str(o, "key") ?? "", Json.Str(o, "path") ?? "", Json.Str(o, "type") ?? "", Json.Num(o, "version"),
            Json.Str(o, "comment") ?? "", Json.Strings(o, "tags").ToArray(), source, Json.Time(o, "updated_at"), Json.Str(o, "updated_by") ?? "",
            Json.MaybeTime(o, "expires_at"), link);
    }
}

/// <summary>A key's record after a write, never its value.</summary>
public sealed record Secret(
    string Id,
    string Key,
    string Path,
    string Type,
    long Version,
    string Comment,
    IReadOnlyList<string> Tags,
    string Fp,
    DateTimeOffset UpdatedAt,
    string UpdatedBy,
    DateTimeOffset? ExpiresAt)
{
    internal static Secret? Parse(JsonElement o) => o.ValueKind != JsonValueKind.Object ? null : new Secret(
        Json.Str(o, "id") ?? "", Json.Str(o, "key") ?? "", Json.Str(o, "path") ?? "", Json.Str(o, "type") ?? "", Json.Num(o, "version"),
        Json.Str(o, "comment") ?? "", Json.Strings(o, "tags").ToArray(), Json.Str(o, "fp") ?? "", Json.Time(o, "updated_at"),
        Json.Str(o, "updated_by") ?? "", Json.MaybeTime(o, "expires_at"));
}

/// <summary>One change to an environment: its number in the project, who made it and when.</summary>
public sealed record Change(long Seq, string Environment, string Path, string Message, string By, DateTimeOffset At, int Keys, string Kind)
{
    internal static Change? Parse(JsonElement o) => o.ValueKind != JsonValueKind.Object ? null : new Change(
        Json.Num(o, "seq"), Json.Str(o, "environment") ?? "", Json.Str(o, "path") ?? "", Json.Str(o, "message") ?? "",
        Json.Str(o, "by") ?? "", Json.Time(o, "at"), (int)Json.Num(o, "keys"), Json.Str(o, "kind") ?? "");
}

/// <summary>
/// What <see cref="RollSecretsClient.SetAsync"/> answers: the change (null when nothing changed:
/// the same value again) and the key's record now.
/// </summary>
public sealed record Written(Change? Change, Secret? Secret, IReadOnlyList<string> Warnings)
{
    internal static Written Parse(JsonElement o) => new(
        o.TryGetProperty("change", out var c) ? Change.Parse(c) : null,
        o.TryGetProperty("secret", out var s) ? Secret.Parse(s) : null,
        Json.Strings(o, "warnings").ToArray());
}

/// <summary>What <see cref="RollSecretsClient.DeleteAsync"/> answers: <see cref="Deleted"/> is false when the key wasn't there.</summary>
public sealed record DeleteResult(bool Deleted, Change? Change);

/// <summary>The few JSON shapes the client reads and writes, without reflection.</summary>
internal static class Json
{
    /// <summary>Parses an answer. A parser's own message can quote the input, so it never reaches the caller.</summary>
    public static JsonDocument Parse(ReadOnlyMemory<byte> data, string what = "the answer isn't JSON")
    {
        try
        {
            return JsonDocument.Parse(data, new JsonDocumentOptions { MaxDepth = 64 });
        }
        catch (JsonException)
        {
            throw new RollSecretsException(0, "invalid", what);
        }
    }

    public static string? Str(JsonElement o, string name) =>
        o.ValueKind == JsonValueKind.Object && o.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;

    public static long Num(JsonElement o, string name) =>
        o.ValueKind == JsonValueKind.Object && o.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.Number && v.TryGetInt64(out var n) ? n : 0;

    public static DateTimeOffset Time(JsonElement o, string name) => DateTimeOffset.FromUnixTimeMilliseconds(Num(o, name));

    public static DateTimeOffset? MaybeTime(JsonElement o, string name) =>
        o.ValueKind == JsonValueKind.Object && o.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.Number && v.TryGetInt64(out var n)
            ? DateTimeOffset.FromUnixTimeMilliseconds(n)
            : null;

    /// <summary>The objects of the array <paramref name="name"/>; anything else in it is skipped.</summary>
    public static IEnumerable<JsonElement> Objects(JsonElement o, string name)
    {
        if (o.ValueKind == JsonValueKind.Object && o.TryGetProperty(name, out var a) && a.ValueKind == JsonValueKind.Array)
        {
            foreach (var x in a.EnumerateArray())
            {
                if (x.ValueKind == JsonValueKind.Object)
                {
                    yield return x;
                }
            }
        }
    }

    /// <summary>For <see cref="Write"/>: the field is written as JSON <c>null</c> (a C# null leaves it out).</summary>
    public static readonly object Null = new();

    public static List<string> Strings(JsonElement o, string name)
    {
        var out_ = new List<string>();
        if (o.ValueKind == JsonValueKind.Object && o.TryGetProperty(name, out var a) && a.ValueKind == JsonValueKind.Array)
        {
            foreach (var s in a.EnumerateArray())
            {
                if (s.ValueKind == JsonValueKind.String)
                {
                    out_.Add(s.GetString()!);
                }
            }
        }
        return out_;
    }

    public static Dictionary<string, string> StringMap(JsonElement o)
    {
        var map = new Dictionary<string, string>();
        if (o.ValueKind == JsonValueKind.Object)
        {
            foreach (var p in o.EnumerateObject())
            {
                if (p.Value.ValueKind == JsonValueKind.String)
                {
                    map[p.Name] = p.Value.GetString()!;
                }
            }
        }
        return map;
    }

    /// <summary>An object of strings, numbers and maps of strings.</summary>
    public static byte[] Write(params (string Name, object? Value)[] fields)
    {
        using var buf = new MemoryStream();
        using (var w = new Utf8JsonWriter(buf))
        {
            w.WriteStartObject();
            foreach (var (name, value) in fields)
            {
                switch (value)
                {
                    case null:
                        break;
                    case var n when ReferenceEquals(n, Null):
                        w.WriteNull(name);
                        break;
                    case string s:
                        w.WriteString(name, s);
                        break;
                    case int i:
                        w.WriteNumber(name, i);
                        break;
                    case long l:
                        w.WriteNumber(name, l);
                        break;
                    case IReadOnlyDictionary<string, string> m:
                        w.WriteStartObject(name);
                        foreach (var (k, v) in m)
                        {
                            w.WriteString(k, v);
                        }
                        w.WriteEndObject();
                        break;
                    default:
                        throw new ArgumentException($"can't write {value.GetType().Name}");
                }
            }
            w.WriteEndObject();
        }
        return buf.ToArray();
    }
}
