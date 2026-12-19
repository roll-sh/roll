using System.Collections.Concurrent;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace Roll.Secrets;

/// <summary>
/// A client for roll secrets (docs/secrets.md, "Consumption"): an environment's values, the runtime
/// resolve (sealed to a key only this process holds, if asked), the digest that changes when the
/// values would, a watch that follows it, one key's record, stored value, code and writes, and
/// encryption keys. It mirrors <c>@roll/secrets</c>, <c>sdk/go/secrets</c> and
/// <c>sdk/java/secrets</c>, with the .NET base class library only.
/// </summary>
/// <remarks>
/// A client holds a roll token (<c>rlt_…</c>) with a rule on the project, the short-lived token a
/// workload identity's login gives (<see cref="RollSecretsOptions.Identity"/>,
/// <see cref="LoginWithIdentityAsync"/>), the operator token, or a person's own sign-in (a
/// connection they signed in themselves, <c>roll login</c>'s <c>rlo_…</c>). Only that last one
/// reads the person's personal overrides in values (docs/secrets.md, "Secrets", Type);
/// <see cref="SetAsync"/> and <see cref="DeleteAsync"/> act on the shared value whoever calls them.
/// It's safe to share between threads; make one and keep it.
/// </remarks>
public sealed class RollSecretsClient : IDisposable
{
    /// <summary>The most of an answer that's read: past it, the answer is refused.</summary>
    private const int MaxBody = 16 << 20;

    /// <summary>The server holds a long poll at most this long.</summary>
    internal static readonly TimeSpan MaxWait = TimeSpan.FromSeconds(25);

    private static readonly MediaTypeHeaderValue JsonType = new("application/json");

    private readonly string _api;
    private readonly HttpClient _http;
    private readonly bool _ownsHttp;
    private readonly TimeSpan _timeout;
    private readonly int _retries;
    private readonly TimeSpan _cacheTtl;
    private readonly int _cacheSize;
    private readonly TimeProvider _clock;
    private readonly Relogin? _login;
    private readonly SemaphoreSlim _whoami = new(1, 1);
    private readonly ConcurrentDictionary<string, Cached> _cache = new();
    // A rolld without `…/values/delta`: reads are full (conditional, with CacheTtl).
    private volatile bool _noDelta;
    private volatile string? _token;
    private volatile string? _project;
    // Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest X-Roll-Seq an
    // answer carried, sent back as X-Roll-Min-Seq, so a read region never answers older than what
    // this client wrote or read.
    private ulong _seq;

    /// <summary>A Values answer kept by CacheTtl, with its digest and stamps, and when it was asked.</summary>
    private sealed record Cached(Held Held, DateTimeOffset At);

    /// <summary>What one request answered: its status, its body and its ETag.</summary>
    private sealed record Answer(HttpStatusCode Status, byte[] Body, string? Etag);

    /// <summary>A client from <paramref name="options"/>, with anything they leave null from the environment.</summary>
    public RollSecretsClient(RollSecretsOptions? options = null)
        : this(options ?? new RollSecretsOptions(), Environment.GetEnvironmentVariable)
    {
    }

    internal RollSecretsClient(RollSecretsOptions o, Func<string, string?> environment)
    {
        string? Env(string k)
        {
            var v = environment(k);
            return string.IsNullOrWhiteSpace(v) ? null : v.Trim();
        }

        var api = o.Api ?? Env("ROLL_API_URL");
        if (string.IsNullOrWhiteSpace(api))
        {
            throw new RollSecretsException(400, "config", "set Api, or ROLL_API_URL");
        }
        var insecure = o.InsecureHttp ?? (Env("ROLL_INSECURE_HTTP")?.Trim().ToLowerInvariant() is "1" or "true" or "yes");
        if (!insecure && PlainHttpElsewhere(api))
        {
            throw new RollSecretsException(400, "config", api + " is plain http:// to another machine: the token would cross the network in the clear. Use https://, or InsecureHttp (ROLL_INSECURE_HTTP=1) on a network you trust");
        }
        _api = api.TrimEnd('/');
        _token = o.Token ?? Env("ROLL_TOKEN");
        _project = o.Project ?? Env("ROLL_PROJECT");
        var identity = o.Identity ?? Env("ROLL_IDENTITY");
        if (_token is null && identity is null)
        {
            throw new RollSecretsException(400, "config", "set a Token (ROLL_TOKEN), or an Identity (ROLL_IDENTITY) for a workload identity");
        }
        if (o.Timeout <= TimeSpan.Zero)
        {
            throw new ArgumentOutOfRangeException(nameof(o.Timeout), "Timeout must be positive");
        }
        _timeout = o.Timeout;
        _retries = Math.Max(0, o.Retries);
        _cacheTtl = o.CacheTtl;
        _cacheSize = Math.Max(0, o.CacheSize);
        _clock = o.TimeProvider ?? TimeProvider.System;
        if (o.HttpClient is not null && o.Handler is not null)
        {
            throw new ArgumentException("give RollSecretsOptions an HttpClient or a Handler, not both");
        }
        if (o.HttpClient is { } http)
        {
            _http = http;
        }
        else if (o.Handler is { } handler)
        {
            NoRedirects(handler);
            _http = new HttpClient(handler, disposeHandler: false) { Timeout = System.Threading.Timeout.InfiniteTimeSpan };
            _ownsHttp = true;
        }
        else
        {
            // Never a redirect, as the Go client's noRedirects: a followed 307 or 308 sends the body
            // again wherever it points (a login's OIDC token, any host).
            _http = new HttpClient(new SocketsHttpHandler { PooledConnectionLifetime = TimeSpan.FromMinutes(2), ConnectTimeout = TimeSpan.FromSeconds(10), AllowAutoRedirect = false })
            {
                Timeout = System.Threading.Timeout.InfiniteTimeSpan, // each request has its own
            };
            _ownsHttp = true;
        }
        if (_token is null)
        {
            // GitHub Actions' token is another service's: asked through the caller's HTTP client, or
            // one of its own (which follows redirects as before), never the client's own for roll.
            var oidcHttp = o.HttpClient;
            var source = o.OidcToken ?? (ct => Oidc.TokenAsync(oidcHttp, _api, Env, ct));
            _login = new Relogin(this, identity!, source);
        }
    }

    /// <summary>
    /// Redirects off on the handler at the end of <paramref name="handler"/>'s chain, as the client's
    /// own: a followed 307 or 308 sends the body again wherever it points (a login's OIDC token).
    /// </summary>
    private static void NoRedirects(HttpMessageHandler handler)
    {
        var h = handler;
        for (int i = 0; i < 32 && h is DelegatingHandler d; i++)
        {
            h = d.InnerHandler ?? throw new ArgumentException("the Handler's chain ends in a DelegatingHandler with no InnerHandler");
        }
        try
        {
            switch (h)
            {
                case SocketsHttpHandler s:
                    s.AllowAutoRedirect = false;
                    break;
                case HttpClientHandler c:
                    c.AllowAutoRedirect = false;
                    break;
            }
        }
        catch (InvalidOperationException)
        {
            throw new ArgumentException("the Handler has already sent a request, so its redirects can't be turned off: give the client a new one");
        }
    }

    /// <summary>
    /// Whether <paramref name="api"/> is plain <c>http://</c> to anything but this machine: a token
    /// sent there crosses the network in the clear. Read from the URL alone (no name is looked up).
    /// </summary>
    public static bool PlainHttpElsewhere(string api)
    {
        if (!Uri.TryCreate(api.Trim(), UriKind.Absolute, out var u) || !string.Equals(u.Scheme, "http", StringComparison.OrdinalIgnoreCase))
        {
            return false;
        }
        var host = u.IdnHost.Trim('[', ']').ToLowerInvariant();
        return !(host == "localhost" || (System.Net.IPAddress.TryParse(host, out var ip) && System.Net.IPAddress.IsLoopback(ip)));
    }

    // Requests.

    /// <summary><see cref="SendOnceAsync"/>, a read tried again <c>Retries</c> times when roll didn't answer or answered 5xx.</summary>
    private async Task<Answer> SendAsync(string? token, HttpMethod method, string path, byte[]? body, string? ifNoneMatch, TimeSpan wait, CancellationToken ct)
    {
        bool read = method == HttpMethod.Get;
        for (int n = 0; ; n++)
        {
            try
            {
                return await SendOnceAsync(token, method, path, body, ifNoneMatch, wait, ct).ConfigureAwait(false);
            }
            catch (RollSecretsException e) when (read && n < _retries && (e.Status >= 500 || (e.Status == 0 && e.Code is "io" or "timeout")))
            {
                // tried again below
            }
            await Task.Delay(TimeSpan.FromMilliseconds(250.0 * (1 << n) * (0.5 + Random.Shared.NextDouble())), ct).ConfigureAwait(false);
        }
    }

    private async Task<Answer> SendOnceAsync(string? token, HttpMethod method, string path, byte[]? body, string? ifNoneMatch, TimeSpan wait, CancellationToken ct)
    {
        using var req = new HttpRequestMessage(method, _api + path);
        if (!string.IsNullOrEmpty(token))
        {
            req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        }
        if (ifNoneMatch is not null)
        {
            req.Headers.TryAddWithoutValidation("If-None-Match", "\"" + ifNoneMatch + "\"");
        }
        ulong seq = Interlocked.Read(ref _seq);
        if (seq != 0)
        {
            req.Headers.TryAddWithoutValidation("X-Roll-Min-Seq", seq.ToString(System.Globalization.CultureInfo.InvariantCulture));
        }
        if (body is not null)
        {
            req.Content = new ByteArrayContent(body);
            req.Content.Headers.ContentType = JsonType;
        }
        using var cts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        cts.CancelAfter(_timeout + wait);
        try
        {
            var sent = req.RequestUri;
            using var res = await _http.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, cts.Token).ConfigureAwait(false);
            if (res.Headers.TryGetValues("X-Roll-Seq", out var seqs))
            {
                Saw(seqs.First(), !res.Headers.Contains("X-Roll-Region"));
            }
            if ((int)res.StatusCode is 301 or 302 or 303 or 307 or 308)
            {
                throw new RollSecretsException((int)res.StatusCode, "redirect", $"roll secrets answered {(int)res.StatusCode} {res.ReasonPhrase}".TrimEnd() + ": a redirect is never followed (the token would go with it), so set the API's URL to where it points");
            }
            if (res.RequestMessage?.RequestUri is { } at && !at.Equals(sent))
            {
                // A caller's HttpClient that follows redirects (it can't be changed from here): its
                // answer is never read.
                throw new RollSecretsException(0, "redirect", "roll secrets answered a redirect and the HttpClient followed it: give RollSecretsOptions an HttpClient whose handler has AllowAutoRedirect = false, and set the API's URL to where it points");
            }
            byte[] data = await ReadBoundedAsync(res, cts.Token).ConfigureAwait(false);
            string? etag = res.Headers.ETag?.Tag.Trim('"');
            int status = (int)res.StatusCode;
            if (status >= 300 && res.StatusCode != HttpStatusCode.NotModified)
            {
                string? message = null, code = null;
                try
                {
                    using var e = JsonDocument.Parse(data);
                    message = Json.Str(e.RootElement, "error");
                    code = Json.Str(e.RootElement, "code");
                }
                catch (JsonException)
                {
                    // the status says it
                }
                TimeSpan? after = status == 429 ? res.Headers.RetryAfter?.Delta : null;
                throw new RollSecretsException(status, code, message ?? $"{status} {res.ReasonPhrase}".Trim(), after);
            }
            return new Answer(res.StatusCode, data, etag);
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            throw new RollSecretsException(0, "timeout", "roll secrets didn't answer in time");
        }
        catch (HttpRequestException e)
        {
            throw new RollSecretsException(0, "io", "roll secrets didn't answer: " + e.Message, e);
        }
    }

    /// <summary>
    /// How far behind the kept X-Roll-Seq the home's answer may be (a minute of beats; a home node's
    /// answer may trail another's by a beat or two): further back, its beacon went back.
    /// </summary>
    private const ulong SeqBack = 60;

    /// <summary>
    /// Keeps an answer's X-Roll-Seq when it's newer: one decimal number of 1 to 20 digits (at most
    /// 2^64 - 1), as rolld takes it back; anything else is ignored. The home's answer (<paramref
    /// name="home"/>: no X-Roll-Region) much further back replaces it: the home's beacon went back
    /// (a restore, a reset), and the kept one would send every read home.
    /// </summary>
    private void Saw(string h, bool home)
    {
        if (h.Length is 0 or > 20 || !h.All(char.IsAsciiDigit)
            || !ulong.TryParse(h, System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out ulong n))
        {
            return;
        }
        for (ulong old = Interlocked.Read(ref _seq); n > old || (home && n < old && old - n > SeqBack);)
        {
            ulong was = Interlocked.CompareExchange(ref _seq, n, old);
            if (was == old)
            {
                return;
            }
            old = was;
        }
    }

    private static async Task<byte[]> ReadBoundedAsync(HttpResponseMessage res, CancellationToken ct)
    {
        using var s = await res.Content.ReadAsStreamAsync(ct).ConfigureAwait(false);
        using var buf = new MemoryStream();
        var chunk = new byte[16 << 10];
        int n;
        while ((n = await s.ReadAsync(chunk, ct).ConfigureAwait(false)) > 0)
        {
            if (buf.Length + n > MaxBody)
            {
                throw new RollSecretsException((int)res.StatusCode, "too_large", "the answer is over 16 MiB");
            }
            buf.Write(chunk, 0, n);
        }
        return buf.ToArray();
    }

    /// <summary>
    /// Runs <paramref name="request"/> with the client's token. A logged-in client's is renewed
    /// first when it's ending, and when the server refuses it: one new login, then once more.
    /// </summary>
    private async Task<Answer> AuthedAsync(Func<string?, Task<Answer>> request, CancellationToken ct)
    {
        if (_login is null)
        {
            return await request(_token).ConfigureAwait(false);
        }
        string t = await _login.TokenAsync(null, ct).ConfigureAwait(false);
        try
        {
            return await request(t).ConfigureAwait(false);
        }
        catch (RollSecretsException e) when (e.Status == 401)
        {
            return await request(await _login.TokenAsync(t, ct).ConfigureAwait(false)).ConfigureAwait(false);
        }
    }

    internal async Task<JsonDocument> CallAsync(HttpMethod method, string path, byte[]? body, CancellationToken ct, TimeSpan wait = default)
    {
        var a = await AuthedAsync(t => SendAsync(t, method, path, body, null, wait, ct), ct).ConfigureAwait(false);
        return Json.Parse(a.Body.Length == 0 ? "{}"u8.ToArray() : a.Body);
    }

    /// <summary><see cref="CallAsync"/> for an answer that's text (an export), not JSON.</summary>
    private async Task<string> CallTextAsync(string path, CancellationToken ct)
    {
        var a = await AuthedAsync(t => SendAsync(t, HttpMethod.Get, path, null, null, TimeSpan.Zero, ct), ct).ConfigureAwait(false);
        return Encoding.UTF8.GetString(a.Body);
    }

    private static string Seg(string s) => Uri.EscapeDataString(s);

    /// <summary><c>…/values</c>' query: the folder, an export's format, and the two switches.</summary>
    private static string ValuesQuery(string? path, string? format, bool resolve, bool dynamic)
    {
        var q = new List<string>(4);
        if (!string.IsNullOrEmpty(path))
        {
            q.Add("path=" + Uri.EscapeDataString(path));
        }
        if (!string.IsNullOrEmpty(format))
        {
            q.Add("format=" + Uri.EscapeDataString(format));
        }
        if (!resolve)
        {
            q.Add("resolve=false");
        }
        if (!dynamic)
        {
            q.Add("dynamic=false");
        }
        return q.Count == 0 ? "" : "?" + string.Join("&", q);
    }

    private static string Query(string? path) => string.IsNullOrEmpty(path) ? "" : "?path=" + Uri.EscapeDataString(path);

    private static string OrRoot(string? path) => string.IsNullOrEmpty(path) ? "/" : path;

    /// <summary>The project: as given, or the token's own (<c>GET /v1/secrets/whoami</c>).</summary>
    public async Task<string> ProjectIdAsync(CancellationToken ct = default)
    {
        if (_project is { } p)
        {
            return p;
        }
        if (_login is not null)
        {
            await _login.TokenAsync(null, ct).ConfigureAwait(false); // a login names its identity's project
        }
        await _whoami.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            if (_project is null)
            {
                using var w = await CallAsync(HttpMethod.Get, "/v1/secrets/whoami", null, ct).ConfigureAwait(false);
                var own = Json.Str(w.RootElement, "project");
                if (string.IsNullOrEmpty(own))
                {
                    throw new RollSecretsException(400, "project", "this token isn't limited to one project: set Project");
                }
                _project = own;
            }
            return _project;
        }
        finally
        {
            _whoami.Release();
        }
    }

    private async Task<string> EnvAsync(string env, CancellationToken ct) =>
        "/v1/secrets/projects/" + Seg(await ProjectIdAsync(ct).ConfigureAwait(false)) + "/environments/" + Seg(env);

    // Reading.

    /// <summary><paramref name="env"/>'s values under <paramref name="path"/> (<c>""</c> for the root), references resolved.</summary>
    public Task<SecretValues> ValuesAsync(string env, string path = "", CancellationToken ct = default) =>
        ValuesAsync(env, new ValuesOptions { Path = path }, ct);

    /// <summary>
    /// <paramref name="env"/>'s values as <paramref name="options"/> say: a folder, without dynamic
    /// credentials (<see cref="ValuesOptions.Dynamic"/>), references as written
    /// (<see cref="ValuesOptions.Resolve"/>), or past <see cref="RollSecretsOptions.CacheTtl"/>
    /// (<see cref="ValuesOptions.Fresh"/>).
    /// </summary>
    public async Task<SecretValues> ValuesAsync(string env, ValuesOptions options, CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(options);
        string e = await EnvAsync(env, ct).ConfigureAwait(false);
        string q = ValuesQuery(options.Path, null, options.Resolve, options.Dynamic);
        if (_cacheTtl <= TimeSpan.Zero || options.Fresh)
        {
            using var d = await CallAsync(HttpMethod.Get, e + "/values" + q, null, ct).ConfigureAwait(false);
            var v = SecretValues.Parse(d.RootElement);
            // A fresh read is the newest answer: a kept one for the same folder goes.
            _cache.TryRemove(e + "/values" + q, out _);
            return v;
        }
        // `…/values/delta` takes `dynamic` but not `resolve`: references as written are read in full.
        return await CachedAsync(e, q, !options.Dynamic, options.Resolve, ct).ConfigureAwait(false);
    }

    /// <summary>
    /// <paramref name="env"/>'s values as text in <paramref name="format"/> (the body of
    /// <c>GET …/values?format=</c>): <c>dotenv</c>, <c>shell</c>, <c>json</c>, <c>yaml</c>,
    /// <c>docker</c> (an <c>--env-file</c>) or <c>kubernetes</c> (a Secret); roll answers 400 for
    /// any other. <see cref="ValuesOptions.Fresh"/> doesn't apply: an export is never kept.
    /// </summary>
    public async Task<string> ExportAsync(string env, string format, ValuesOptions? options = null, CancellationToken ct = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(format);
        var o = options ?? new ValuesOptions();
        string e = await EnvAsync(env, ct).ConfigureAwait(false);
        return await CallTextAsync(e + "/values" + ValuesQuery(o.Path, format, o.Resolve, o.Dynamic), ct).ConfigureAwait(false);
    }

    /// <summary>
    /// From memory within CacheTtl, else asks for what changed since the kept answer
    /// (<c>…/values/delta</c>; the full set when nothing is kept). Where that fails, a conditional
    /// read: a 304 keeps the values. <paramref name="e"/> is the environment's route,
    /// <paramref name="q"/> the query.
    /// </summary>
    private async Task<SecretValues> CachedAsync(string e, string q, bool noDynamic, bool delta, CancellationToken ct)
    {
        string url = e + "/values" + q;
        _cache.TryGetValue(url, out var hit);
        if (hit is not null && _clock.GetUtcNow() - hit.At < _cacheTtl)
        {
            return hit.Held.Values!;
        }
        bool off = hit?.Held.Off ?? false;
        if (delta && !off && !_noDelta)
        {
            var h = hit?.Held.Copy() ?? new Held();
            var dv = await TryDeltaAsync(e + "/values/delta" + q, h, ct).ConfigureAwait(false);
            if (dv is not null)
            {
                Keep(url, h, noDynamic);
                return dv;
            }
            off = h.Off;
        }
        string sep = url.Contains('?') ? "&" : "?";
        string? tag = hit is not null && hit.Held.Digest.Length > 0 ? hit.Held.Digest : null;
        var a = await AuthedAsync(t => SendAsync(t, HttpMethod.Get, url + sep + "digest=1", null, tag, TimeSpan.Zero, ct), ct).ConfigureAwait(false);
        if (a.Status == HttpStatusCode.NotModified && hit is not null)
        {
            var k = hit.Held.Copy();
            k.Off = off;
            Keep(url, k, noDynamic);
            return k.Values!;
        }
        using var d = Json.Parse(a.Body);
        var v = SecretValues.Parse(d.RootElement);
        // Never kept: an answer with nothing to revalidate by.
        if (string.IsNullOrEmpty(a.Etag))
        {
            _cache.TryRemove(url, out _);
            return v;
        }
        var kept = new Held { Values = v.Digest.Length > 0 ? v : v.With(new Dictionary<string, string>(v.Values), a.Etag), Digest = a.Etag, Off = off };
        Keep(url, kept, noDynamic);
        return kept.Values;
    }

    /// <summary>
    /// Keeps an answer for CacheTtl, unless it holds dynamic credentials (they end with their
    /// lease; with <paramref name="noDynamic"/> there are none, only their names) or a key that
    /// didn't resolve (the digest may not move when the link recovers). Past CacheSize, the folder
    /// read longest ago goes.
    /// </summary>
    private void Keep(string url, Held h, bool noDynamic)
    {
        if (h.Values is null || (h.Values.Dynamic.Count > 0 && !noDynamic) || h.Values.Problems.Count > 0)
        {
            _cache.TryRemove(url, out _);
            return;
        }
        lock (_cache)
        {
            while (_cacheSize > 0 && !_cache.ContainsKey(url) && _cache.Count >= _cacheSize)
            {
                _cache.TryRemove(_cache.MinBy(x => x.Value.At).Key, out _);
            }
            _cache[url] = new Cached(h, _clock.GetUtcNow());
        }
    }

    /// <summary>
    /// <see cref="ReadDeltaAsync"/>, or null where it fails and the caller reads in full instead:
    /// a rolld without the route (404, 405) from then on, a claim past what it takes (413) for
    /// that folder, anything else this once. A cancelled read is thrown.
    /// </summary>
    private async Task<SecretValues?> TryDeltaAsync(string url, Held h, CancellationToken ct)
    {
        try
        {
            return await ReadDeltaAsync(url, h, ct).ConfigureAwait(false);
        }
        catch (RollSecretsException e) when (!ct.IsCancellationRequested)
        {
            if (e.Status is 404 or 405)
            {
                _noDelta = true;
            }
            else if (e.Status == 413)
            {
                h.Off = true;
            }
            return null;
        }
        catch (Exception) when (!ct.IsCancellationRequested)
        {
            return null;
        }
    }

    /// <summary>
    /// Asks <paramref name="url"/> (<c>…/values/delta?…</c>) for what changed since the answer
    /// <paramref name="h"/> holds and merges it in, leaving the new answer in <paramref name="h"/>:
    /// the full set when it holds nothing it may claim (nothing yet, problems, no basis) or when
    /// rolld answers it. On any failure <paramref name="h"/> holds nothing, so the next claim asks
    /// for the full set.
    /// </summary>
    private async Task<SecretValues> ReadDeltaAsync(string url, Held h, CancellationToken ct)
    {
        byte[] claim = h.Values is not null && h.Basis.Length > 0 && h.Values.Problems.Count == 0
            ? Json.Write(("digest", h.Digest), ("basis", h.Basis), ("stamps", h.Stamps))
            : Json.Write();
        JsonDocument d;
        try
        {
            d = await CallAsync(HttpMethod.Post, url, claim, ct).ConfigureAwait(false);
        }
        catch
        {
            h.Clear();
            throw;
        }
        using (d)
        {
            var o = d.RootElement;
            var v = SecretValues.Parse(o);
            var stamps = o.TryGetProperty("stamps", out var s) ? Json.StringMap(s) : new Dictionary<string, string>();
            var values = new Dictionary<string, string>(v.Values);
            if (o.TryGetProperty("delta", out var delta) && delta.ValueKind == JsonValueKind.True && h.Values is not null)
            {
                values = new Dictionary<string, string>(h.Values.Values);
                var kept = new Dictionary<string, string>(h.Stamps);
                foreach (var k in Json.Strings(o, "removed"))
                {
                    values.Remove(k);
                    kept.Remove(k);
                }
                foreach (var (k, x) in v.Values)
                {
                    values[k] = x;
                }
                foreach (var (k, x) in stamps)
                {
                    kept[k] = x;
                }
                stamps = kept;
            }
            v = v.With(values, Json.Str(o, "digest") ?? "");
            h.Values = v;
            h.Digest = v.Digest;
            h.Basis = Json.Str(o, "basis") ?? "";
            h.Stamps = stamps;
            return v;
        }
    }

    /// <summary>
    /// One key's value under <paramref name="path"/>, references resolved
    /// (<c>GET …/secrets/{key}/value</c>: one read, audited as such). For many keys, or a key read
    /// per request with <see cref="RollSecretsOptions.CacheTtl"/>, read <see cref="ValuesAsync(string, string, CancellationToken)"/>
    /// once instead.
    /// </summary>
    /// <exception cref="RollSecretsException">404 when there's no such key, 409 <c>unresolved</c> when it doesn't resolve.</exception>
    public async Task<string> GetAsync(string env, string path, string key, CancellationToken ct = default)
    {
        string url = await EnvAsync(env, ct).ConfigureAwait(false) + "/secrets/" + Seg(key) + "/value" + Query(path);
        using var d = await CallAsync(HttpMethod.Get, url, null, ct).ConfigureAwait(false);
        var problems = SecretValues.Parse(d.RootElement).Problems;
        if (problems.Count > 0)
        {
            throw new RollSecretsException(409, "unresolved", $"{key} doesn't resolve: {problems[0].Description}");
        }
        return Json.Str(d.RootElement, "value") ?? throw new RollSecretsException(0, "invalid", "the answer has no value");
    }

    private async Task<string> SecretUrlAsync(string env, string path, string key, string suffix, CancellationToken ct)
    {
        ArgumentException.ThrowIfNullOrEmpty(key);
        return await EnvAsync(env, ct).ConfigureAwait(false) + "/secrets/" + Seg(key) + suffix + Query(path);
    }

    /// <summary>
    /// <paramref name="key"/>'s record as <paramref name="path"/>'s folder (<c>""</c> for the root)
    /// sees it, without its value: its version, comment, link kind and where it's set
    /// (<see cref="SecretInfo.Source"/>: its own, a base's or an import's). Null when the folder has
    /// no such key.
    /// </summary>
    public async Task<SecretInfo?> SecretAsync(string env, string path, string key, CancellationToken ct = default)
    {
        string url = await SecretUrlAsync(env, path, key, "", ct).ConfigureAwait(false);
        try
        {
            using var d = await CallAsync(HttpMethod.Get, url, null, ct).ConfigureAwait(false);
            return SecretInfo.Parse(d.RootElement);
        }
        catch (RollSecretsException e) when (e.Status == 404)
        {
            return null;
        }
    }

    /// <summary>
    /// <paramref name="key"/>'s value as stored, references left as written (<c>resolve=false</c>).
    /// A reveal: the token needs <c>reveal</c>, the read is audited, and
    /// <see cref="RollSecretsOptions.CacheTtl"/> never keeps it. A linked key's value still comes
    /// from its link.
    /// </summary>
    /// <exception cref="RollSecretsException">
    /// 404 when there's no such key; 409 <c>unresolved</c> when it doesn't read (sensitive, a link
    /// that failed). No error holds the value.
    /// </exception>
    public async Task<string> StoredValueAsync(string env, string path, string key, CancellationToken ct = default)
    {
        string url = await SecretUrlAsync(env, path, key, "/value", ct).ConfigureAwait(false);
        using var d = await CallAsync(HttpMethod.Get, url + (url.Contains('?') ? "&" : "?") + "resolve=false", null, ct).ConfigureAwait(false);
        var problems = SecretValues.Parse(d.RootElement).Problems;
        if (problems.Count > 0)
        {
            throw new RollSecretsException(409, "unresolved", $"{key} doesn't read: {problems[0].Description}");
        }
        return Json.Str(d.RootElement, "value") ?? throw new RollSecretsException(502, null, $"the answer for {key} has no value");
    }

    /// <summary>
    /// Sets <paramref name="key"/> to <paramref name="value"/> in <paramref name="path"/>'s folder
    /// (<c>""</c> for the root), replacing a link the key had; the shared value, whoever the token
    /// is. <paramref name="comment"/> (null keeps the key's) and the change's
    /// <paramref name="message"/> are optional. Answers the change and the key's new version; the
    /// same value again writes nothing (<see cref="Written.Change"/> null). Drops every kept
    /// <see cref="ValuesAsync(string, ValuesOptions, CancellationToken)"/> answer, also when it fails.
    /// </summary>
    /// <exception cref="RollSecretsException">
    /// 409 <c>approval_required</c> for a protected environment or a folder that needs approval (open
    /// a change request instead). No error holds the value.
    /// </exception>
    public async Task<Written> SetAsync(string env, string path, string key, string value, string? comment = null, string? message = null, CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(value);
        try
        {
            string url = await SecretUrlAsync(env, path, key, "", ct).ConfigureAwait(false);
            var body = Json.Write(("value", value), ("link", Json.Null), ("comment", comment), ("message", string.IsNullOrEmpty(message) ? null : message));
            using var d = await CallAsync(HttpMethod.Put, url, body, ct).ConfigureAwait(false);
            return Written.Parse(d.RootElement);
        }
        finally
        {
            _cache.Clear();
        }
    }

    /// <summary>
    /// Deletes <paramref name="key"/> from <paramref name="path"/>'s folder (the shared value). A
    /// key that isn't there (or only shows through a base or an import) is
    /// <see cref="DeleteResult.Deleted"/> false, not an error; <c>approval_required</c> as for
    /// <see cref="SetAsync"/>. Drops every kept values answer.
    /// </summary>
    public async Task<DeleteResult> DeleteAsync(string env, string path, string key, CancellationToken ct = default)
    {
        try
        {
            string url = await SecretUrlAsync(env, path, key, "", ct).ConfigureAwait(false);
            using var d = await CallAsync(HttpMethod.Delete, url, null, ct).ConfigureAwait(false);
            return new DeleteResult(true, Written.Parse(d.RootElement).Change);
        }
        catch (RollSecretsException e) when (e.Status == 404)
        {
            return new DeleteResult(false, null);
        }
        finally
        {
            _cache.Clear();
        }
    }

    /// <summary>
    /// The current code of <paramref name="env"/>'s TOTP key <paramref name="key"/> (docs/secrets.md,
    /// "TOTP keys"). It needs <c>reveal</c>, as reading the seed does, and is audited without the
    /// code; a key that isn't a TOTP key is a 400. <see cref="Totp.At"/> computes one locally.
    /// </summary>
    public async Task<Totp> TotpAsync(string env, string path, string key, CancellationToken ct = default)
    {
        using var d = await CallAsync(HttpMethod.Get, await SecretUrlAsync(env, path, key, "/totp", ct).ConfigureAwait(false), null, ct).ConfigureAwait(false);
        return Totp.Parse(d.RootElement);
    }

    /// <summary>
    /// <paramref name="env"/>'s values as <paramref name="consumer"/> (<c>app:web</c>), what a
    /// running service gets: dynamic credentials' leases are the consumer's, and the read is the
    /// consumer's in the audit log.
    /// </summary>
    public async Task<SecretValues> ResolveAsync(string env, string path, string consumer, CancellationToken ct = default)
    {
        var body = Json.Write(("consumer", consumer), ("path", OrRoot(path)));
        using var d = await CallAsync(HttpMethod.Post, await EnvAsync(env, ct).ConfigureAwait(false) + "/resolve", body, ct).ConfigureAwait(false);
        return SecretValues.Parse(d.RootElement);
    }

    /// <summary>
    /// <see cref="ResolveAsync"/> with the values sealed to <paramref name="key"/> on the server and
    /// opened here: they are never in the clear between the two. They open only as the project,
    /// <paramref name="env"/>, <paramref name="path"/> and <paramref name="consumer"/> asked for (code <c>sealed_context</c>
    /// for a box sealed for anything else).
    /// </summary>
    public async Task<SecretValues> ResolveSealedAsync(string env, string path, string consumer, SealKey key, CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(key);
        var body = Json.Write(("consumer", consumer), ("path", OrRoot(path)), ("seal_to", key.PublicKey), ("seal_version", 2));
        using var d = await CallAsync(HttpMethod.Post, await EnvAsync(env, ct).ConfigureAwait(false) + "/resolve", body, ct).ConfigureAwait(false);
        var o = d.RootElement;
        if (!o.TryGetProperty("sealed", out var s) || s.ValueKind != JsonValueKind.Object)
        {
            throw new RollSecretsException(0, "invalid", "the answer isn't sealed");
        }
        // Opened only as what was asked: the context the answer carries isn't trusted.
        string want = SealContext(await ProjectIdAsync(ct).ConfigureAwait(false), env, path, consumer);
        string? context = Json.Str(o, "context");
        if (context != want)
        {
            throw new RollSecretsException(502, "sealed_context", $"the sealed values are for {context}, not {want}");
        }
        // Compared whole, never narrowed: 4294967297 isn't version 1.
        long v = Json.Num(s, "v");
        var box = new Sealed(v == (int)v ? (int)v : 0, Json.Str(s, "epk") ?? "", Json.Str(s, "nonce") ?? "", Json.Str(s, "ct") ?? "");
        byte[] plain;
        try
        {
            plain = key.Open(box, want);
        }
        catch (CryptographicException)
        {
            throw new RollSecretsException(0, "sealed", "the sealed values don't open with this key");
        }
        try
        {
            using var values = Json.Parse(plain, "the sealed values aren't a map");
            if (values.RootElement.ValueKind != JsonValueKind.Object)
            {
                throw new RollSecretsException(0, "invalid", "the sealed values aren't a map");
            }
            return SecretValues.Parse(o, Json.StringMap(values.RootElement));
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plain);
        }
    }

    /// <summary>
    /// The associated data rolld seals a resolve's values with when asked for <c>seal_version</c> 2
    /// (crates/roll-secrets/src/api.rs, <c>resolve</c>): the folder in its one spelling, so a box
    /// for another folder of <paramref name="env"/> doesn't open as this one.
    /// </summary>
    internal static string SealContext(string project, string env, string path, string consumer)
    {
        string folder = OrRoot(path);
        if (folder.Length > 1 && folder.EndsWith('/'))
        {
            folder = folder[..^1];
        }
        return $"roll-secrets:v2:{project}:{env}:{folder}:{consumer.Trim()}";
    }

    /// <summary>Moves whenever <paramref name="env"/>'s values under <paramref name="path"/> would; it reads no value.</summary>
    public Task<string> DigestAsync(string env, string path = "", CancellationToken ct = default) =>
        DigestSinceAsync(env, path, null, TimeSpan.Zero, ct);

    /// <summary>
    /// A long poll of the digest: it answers as soon as it differs from <paramref name="since"/>, or
    /// with the same one once <paramref name="wait"/> (at most 25 s, the server's limit) runs out. A
    /// server without long polls answers at once. No <paramref name="since"/>, or a wait under a
    /// second: an ordinary read.
    /// </summary>
    public async Task<string> DigestSinceAsync(string env, string path, string? since, TimeSpan wait, CancellationToken ct = default)
    {
        string q = Query(path);
        TimeSpan held = TimeSpan.Zero;
        if (!string.IsNullOrEmpty(since) && wait >= TimeSpan.FromSeconds(1))
        {
            long seconds = Math.Min((long)MaxWait.TotalSeconds, (long)Math.Round(wait.TotalSeconds));
            held = TimeSpan.FromSeconds(seconds);
            q += (q.Length == 0 ? "?" : "&") + "since=" + Uri.EscapeDataString(since) + "&wait=" + seconds;
        }
        using var d = await CallAsync(HttpMethod.Get, await EnvAsync(env, ct).ConfigureAwait(false) + "/digest" + q, null, ct, held).ConfigureAwait(false);
        return Json.Str(d.RootElement, "digest") ?? throw new RollSecretsException(0, "invalid", "the answer has no digest");
    }

    /// <summary>Pushes a dynamic lease's expiry out by <paramref name="ttlMinutes"/> (0: its link's TTL).</summary>
    public async Task<Lease> RenewAsync(string lease, int ttlMinutes = 0, CancellationToken ct = default)
    {
        var body = Json.Write(("ttl_minutes", ttlMinutes > 0 ? ttlMinutes : null));
        string url = "/v1/secrets/projects/" + Seg(await ProjectIdAsync(ct).ConfigureAwait(false)) + "/leases/" + Seg(lease) + "/renew";
        using var d = await CallAsync(HttpMethod.Post, url, body, ct).ConfigureAwait(false);
        return Lease.Parse(d.RootElement);
    }

    /// <summary>Ends a dynamic lease now (<c>DELETE …/leases/{id}</c>): its credential stops working.</summary>
    public async Task RevokeAsync(string lease, CancellationToken ct = default)
    {
        string url = "/v1/secrets/projects/" + Seg(await ProjectIdAsync(ct).ConfigureAwait(false)) + "/leases/" + Seg(lease);
        using var d = await CallAsync(HttpMethod.Delete, url, null, ct).ConfigureAwait(false);
    }

    // Encryption keys.

    /// <summary>
    /// The project's encryption key <paramref name="name"/> (docs/secrets.md, "Encryption keys"):
    /// data is encrypted, signed and HMACed by roll, and the key never leaves it. It asks roll
    /// nothing until it's used.
    /// </summary>
    public Transit Transit(string name)
    {
        ArgumentException.ThrowIfNullOrEmpty(name);
        return new Transit(this, name);
    }

    // Watching.

    /// <summary>
    /// Calls <see cref="WatchOptions.OnChange"/> with <paramref name="env"/>'s values now, then
    /// again whenever its digest moves, renewing the dynamic leases of the latest values meanwhile
    /// (as <c>roll run --watch</c> does), until the watch is disposed. It long-polls, so a change
    /// arrives within a second or two; a server that answers at once is asked again every
    /// <see cref="WatchOptions.Every"/>.
    /// </summary>
    public SecretsWatch Watch(string env, WatchOptions options)
    {
        ArgumentNullException.ThrowIfNull(options);
        ArgumentNullException.ThrowIfNull(options.OnChange);
        if (options.Every <= TimeSpan.Zero || options.RenewEvery <= TimeSpan.Zero)
        {
            throw new ArgumentOutOfRangeException(nameof(options), "Every and RenewEvery must be positive");
        }
        return new SecretsWatch(this, env, options);
    }

    /// <summary><see cref="Watch(string, WatchOptions)"/> at the root with the defaults.</summary>
    public SecretsWatch Watch(string env, Action<SecretValues> onChange) => Watch(env, new WatchOptions { OnChange = onChange });

    /// <summary>
    /// A watch's read after the digest moved: as the consumer (<c>…/resolve</c> has no delta
    /// route, so the whole folder), else only what changed since the answer <paramref name="h"/>
    /// holds. Any failure of the delta reads in full (a rolld without the route: from then on).
    /// </summary>
    internal async Task<SecretValues> LoadAsync(string env, WatchOptions o, Held h, CancellationToken ct)
    {
        if (o.Consumer is { } consumer)
        {
            return await ResolveAsync(env, o.Path, consumer, ct).ConfigureAwait(false);
        }
        if (!h.Off && !_noDelta)
        {
            string e = await EnvAsync(env, ct).ConfigureAwait(false);
            var v = await TryDeltaAsync(e + "/values/delta" + Query(o.Path), h, ct).ConfigureAwait(false);
            if (v is not null)
            {
                // The newest answer: a kept one for the folder goes.
                _cache.TryRemove(e + "/values" + Query(o.Path), out _);
                return v;
            }
        }
        return await ValuesAsync(env, new ValuesOptions { Path = o.Path, Fresh = true }, ct).ConfigureAwait(false);
    }

    // Workload identities.

    /// <summary>
    /// A client logged in as the workload identity <paramref name="identity"/> (<c>idn_…</c>;
    /// docs/secrets.md, "Workload identities") with the workload's own OIDC token from
    /// <paramref name="tokenSource"/>, asked afresh for each login: nothing long-lived in its
    /// settings. It logs in again before the roll token ends and when the server refuses it. The
    /// project is the identity's unless <paramref name="options"/> say otherwise; their
    /// <c>Api</c>, <c>Token</c> and <c>Identity</c> are ignored, and nothing comes from the
    /// environment (<see cref="Oidc.TokenFromEnvAsync"/> is the environment's token source).
    /// </summary>
    /// <exception cref="RollSecretsException">The first login failed.</exception>
    public static async Task<RollSecretsClient> LoginWithIdentityAsync(string api, string identity, Func<CancellationToken, Task<string>> tokenSource,
        RollSecretsOptions? options = null, CancellationToken ct = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(api);
        ArgumentException.ThrowIfNullOrEmpty(identity);
        ArgumentNullException.ThrowIfNull(tokenSource);
        var o = options ?? new RollSecretsOptions();
        var c = new RollSecretsClient(new RollSecretsOptions
        {
            Api = api,
            Identity = identity,
            OidcToken = tokenSource,
            Project = o.Project,
            HttpClient = o.HttpClient,
            Handler = o.Handler,
            Timeout = o.Timeout,
            CacheTtl = o.CacheTtl,
            CacheSize = o.CacheSize,
            TimeProvider = o.TimeProvider,
        }, _ => null);
        try
        {
            await c._login!.TokenAsync(null, ct).ConfigureAwait(false);
            return c;
        }
        catch
        {
            c.Dispose();
            throw;
        }
    }

    /// <summary>
    /// Keeps a logged-in client's token fresh: a new login once less than a fifth of its life (at
    /// least a minute) is left, or when the server refuses it.
    /// </summary>
    private sealed class Relogin(RollSecretsClient c, string identity, Func<CancellationToken, Task<string>> source)
    {
        private readonly SemaphoreSlim _gate = new(1, 1);
        private DateTimeOffset _issued;
        private DateTimeOffset? _expires;

        /// <summary>The client's token, renewed first when it's about to end (or <paramref name="stale"/>: refused).</summary>
        public async Task<string> TokenAsync(string? stale, CancellationToken ct)
        {
            await _gate.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                var now = DateTimeOffset.UtcNow;
                if (c._token is null)
                {
                    await RenewAsync(ct).ConfigureAwait(false);
                    return c._token!;
                }
                bool refused = stale is not null && stale == c._token;
                bool ending = false;
                if (_expires is { } expires)
                {
                    var margin = (expires - _issued) / 5;
                    ending = now > expires - (margin < TimeSpan.FromMinutes(1) ? TimeSpan.FromMinutes(1) : margin);
                }
                if (refused || ending)
                {
                    try
                    {
                        await RenewAsync(ct).ConfigureAwait(false);
                    }
                    catch (RollSecretsException) when (!refused && now < _expires)
                    {
                        // Renewing early that fails keeps the token until it really ends (the
                        // identity provider or roll may be down for a moment).
                    }
                }
                return c._token!;
            }
            finally
            {
                _gate.Release();
            }
        }

        private async Task RenewAsync(CancellationToken ct)
        {
            string oidc = await source(ct).ConfigureAwait(false) ?? "";
            var body = Json.Write(("identity", identity), ("token", oidc.Trim()));
            var a = await c.SendAsync(null, HttpMethod.Post, "/v1/secrets/login", body, null, TimeSpan.Zero, ct).ConfigureAwait(false);
            using var d = Json.Parse(a.Body);
            var t = Json.Str(d.RootElement, "token");
            if (string.IsNullOrEmpty(t))
            {
                throw new RollSecretsException(0, "invalid", "the login answered no token");
            }
            c._token = t;
            _issued = DateTimeOffset.UtcNow;
            long expires = Json.Num(d.RootElement, "expires_at");
            // An answer without an expiry is renewed only when the server refuses it.
            _expires = expires > 0 ? DateTimeOffset.FromUnixTimeMilliseconds(expires) : null;
            if (c._project is null && Json.Str(d.RootElement, "project") is { Length: > 0 } p)
            {
                c._project = p;
            }
        }
    }

    /// <summary>Forgets kept answers and, if the client made its own HTTP client, closes it.</summary>
    public void Dispose()
    {
        _cache.Clear();
        if (_ownsHttp)
        {
            _http.Dispose();
        }
    }

    /// <summary>Names the API and the project, never the token.</summary>
    public override string ToString() => $"RollSecretsClient {{ {_api}{(_project is { } p ? ", " + p : "")} }}";
}

/// <summary>
/// A folder's last answer with every key's stamp, so a read after a change asks only for what
/// changed (<c>…/values/delta</c>, docs/secrets.md "Delta reads"): what a watch keeps, and what
/// CacheTtl keeps. <see cref="Off"/>: the folder's claim is past what rolld takes (a 413); its
/// reads are full.
/// </summary>
internal sealed class Held
{
    public SecretValues? Values;
    public string Digest = "";
    public string Basis = "";
    public IReadOnlyDictionary<string, string> Stamps = new Dictionary<string, string>();
    public bool Off;

    public Held Copy() => new() { Values = Values, Digest = Digest, Basis = Basis, Stamps = Stamps, Off = Off };

    public void Clear()
    {
        Values = null;
        Digest = "";
        Basis = "";
        Stamps = new Dictionary<string, string>();
    }
}
