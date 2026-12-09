namespace Roll.Secrets;

/// <summary>
/// How a <see cref="RollSecretsClient"/> is made. Anything left null comes from the environment,
/// as <c>roll run</c> reads it: <c>ROLL_API_URL</c>, then <c>ROLL_TOKEN</c>, or
/// <c>ROLL_IDENTITY</c> with the workload's OIDC token from <c>ROLL_OIDC_TOKEN</c>,
/// <c>ROLL_OIDC_TOKEN_FILE</c> (a Kubernetes projected token) or GitHub Actions (audience
/// <c>ROLL_OIDC_AUDIENCE</c>, default the API's URL); <c>ROLL_PROJECT</c> names the project when
/// the token doesn't.
/// </summary>
/// <remarks>A class, not a record: its <c>ToString</c> never prints the token.</remarks>
public sealed class RollSecretsOptions
{
    /// <summary>rolld's API, e.g. <c>https://api.roll.example</c> (no trailing <c>/v1</c>).</summary>
    public string? Api { get; set; }

    /// <summary>
    /// Who the client is: a roll token (<c>rlt_…</c>) with a rule on the project, the operator
    /// token, or a person's own sign-in (a connection they signed in themselves, <c>roll login</c>'s
    /// <c>rlo_…</c>). Only that last one reads the person's personal overrides in values
    /// (docs/secrets.md, "Secrets", Type); every other caller reads the shared ones, and
    /// <see cref="RollSecretsClient.SetAsync"/> and <see cref="RollSecretsClient.DeleteAsync"/> act on
    /// the shared value. A workload identity logs in instead (<see cref="Identity"/>).
    /// </summary>
    public string? Token { get; set; }

    /// <summary>The project's id (<c>prj_…</c>). A token with a rule on one project knows it.</summary>
    public string? Project { get; set; }

    /// <summary>
    /// Log in as a workload identity (<c>idn_…</c>) with the workload's own OIDC token instead of a
    /// token: the client logs in again before the roll token ends, and when the server refuses it.
    /// Ignored when a token is set.
    /// </summary>
    public string? Identity { get; set; }

    /// <summary>
    /// Where the identity's OIDC token comes from, asked again for each login. Null: the
    /// environment (<c>ROLL_OIDC_TOKEN</c>, <c>ROLL_OIDC_TOKEN_FILE</c>, GitHub Actions).
    /// </summary>
    public Func<CancellationToken, Task<string>>? OidcToken { get; set; }

    /// <summary>
    /// The HTTP client requests go through (its own <c>Timeout</c> applies too: keep it over 55 s
    /// for long polls). Null: one of the client's own, which never follows a redirect. roll never
    /// redirects, and an HttpClient can't be changed from outside, so build yours on a handler with
    /// <c>AllowAutoRedirect = false</c>: a 3xx is then a <see cref="RollSecretsException"/> with the
    /// code <c>redirect</c>. An answer a following client got from where a redirect pointed is the
    /// same error, never read, but the request (without <c>Authorization</c>; a 307's or 308's body
    /// with it) has gone there. Prefer <see cref="Handler"/>, which the client keeps from following.
    /// </summary>
    public HttpClient? HttpClient { get; set; }

    /// <summary>
    /// The handler requests go through (a proxy, client certificates, a delegating handler of your
    /// own), in place of <see cref="HttpClient"/> (not both). The client turns redirects off on the
    /// handler at the end of its chain (a <c>SocketsHttpHandler</c> or <c>HttpClientHandler</c>),
    /// whatever it was given, so a 3xx is a <see cref="RollSecretsException"/> with the code
    /// <c>redirect</c> and nothing goes where it points; a handler that has already sent a request
    /// can't be changed, and is refused. The client doesn't dispose it.
    /// </summary>
    public HttpMessageHandler? Handler { get; set; }

    /// <summary>Each request's timeout (default 30 s); a long poll gets its wait on top.</summary>
    public TimeSpan Timeout { get; set; } = TimeSpan.FromSeconds(30);

    /// <summary>
    /// How many times a read (a GET) is tried again when roll didn't answer or answered 5xx, after
    /// 250 ms and then 500 ms (with jitter), as every roll client does: 2 by default, 0 for none.
    /// Never a write, and never a 4xx.
    /// </summary>
    public int Retries { get; set; } = 2;

    /// <summary>
    /// Lets the API be plain <c>http://</c> on another machine, the token in the clear (a network
    /// you trust). Null (the default): <c>ROLL_INSECURE_HTTP=1</c> says. Without it, only
    /// <c>https://</c> or loopback: the client refuses anything else (400, <c>config</c>).
    /// </summary>
    public bool? InsecureHttp { get; set; }

    /// <summary>
    /// Keep <see cref="RollSecretsClient.ValuesAsync(string, ValuesOptions, CancellationToken)"/> answers this long and answer from memory
    /// meanwhile; after that, ask again with the answer's digest and every key's stamp
    /// (<c>…/values/delta</c>): an unchanged folder costs what a 304 does, and a changed one only
    /// its changed keys. A folder holding dynamic credentials is never kept (they end with their
    /// lease; a read with <see cref="ValuesOptions.Dynamic"/> false holds none, only their names), nor one that didn't resolve, nor a full read's answer without an ETag. Zero (the
    /// default): off.
    /// </summary>
    public TimeSpan CacheTtl { get; set; } = TimeSpan.Zero;

    /// <summary>
    /// How many folders <see cref="CacheTtl"/> keeps; past it, the one read longest ago goes. Zero
    /// (the default): no cap.
    /// </summary>
    public int CacheSize { get; set; }

    /// <summary>The clock the cache's TTL is measured with (for tests).</summary>
    public TimeProvider TimeProvider { get; set; } = TimeProvider.System;
}

/// <summary>How <see cref="RollSecretsClient.ValuesAsync(string, ValuesOptions, CancellationToken)"/> and <see cref="RollSecretsClient.ExportAsync"/> read.</summary>
public sealed record ValuesOptions
{
    /// <summary>The folder (<c>""</c>, the default, for the root).</summary>
    public string Path { get; init; } = "";

    /// <summary>
    /// False: no dynamic credential is issued (<c>dynamic=false</c>), for a reader that can't renew
    /// a lease: those keys are left out and named in <see cref="SecretValues.Dynamic"/>, and such an
    /// answer may be kept by <see cref="RollSecretsOptions.CacheTtl"/>.
    /// </summary>
    public bool Dynamic { get; init; } = true;

    /// <summary>False: references as written (<c>resolve=false</c>), not their values.</summary>
    public bool Resolve { get; init; } = true;

    /// <summary>
    /// True: past <see cref="RollSecretsOptions.CacheTtl"/>, a read from roll whose answer replaces
    /// a kept one (what a watch that saw the digest move does).
    /// </summary>
    public bool Fresh { get; init; }
}
