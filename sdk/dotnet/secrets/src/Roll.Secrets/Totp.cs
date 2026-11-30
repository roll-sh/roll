using System.Globalization;
using System.Security.Cryptography;
using System.Text.Json;

namespace Roll.Secrets;

/// <summary>
/// A TOTP key's one-time code (docs/secrets.md, "TOTP keys") and when it stops being valid:
/// <see cref="RollSecretsClient.TotpAsync"/> asks roll for it, <see cref="At"/> computes it from a
/// seed a sealed resolve already gave. <see cref="Code"/> is a credential: <see cref="ToString"/>
/// never prints it.
/// </summary>
public sealed class Totp
{
    private Totp(string code, DateTimeOffset expiresAt, int period)
    {
        Code = code;
        ExpiresAt = expiresAt;
        Period = period;
    }

    /// <summary>The code. Don't log it.</summary>
    public string Code { get; }

    /// <summary>The end of the code's step.</summary>
    public DateTimeOffset ExpiresAt { get; }

    /// <summary>How many seconds each code is valid for.</summary>
    public int Period { get; }

    internal static Totp Parse(JsonElement o) =>
        new(Json.Str(o, "code") ?? throw new RollSecretsException(0, "invalid", "the answer has no code"), Json.Time(o, "expires_at"), (int)Json.Num(o, "period"));

    /// <summary>
    /// The code of <paramref name="seed"/> at <paramref name="at"/> (now by default), as roll
    /// computes it (RFC 6238). A seed is an <c>otpauth://totp/…</c> URI (<c>algorithm</c> SHA1,
    /// SHA256 or SHA512, <c>digits</c> 6–8, <c>period</c> 15–120 s) or bare base32 (SHA1, 6 digits,
    /// 30 s).
    /// </summary>
    /// <exception cref="ArgumentException">The seed doesn't parse; the message never quotes it.</exception>
    public static Totp At(string seed, DateTimeOffset? at = null)
    {
        ArgumentNullException.ThrowIfNull(seed);
        seed = seed.Trim();
        string alg = "SHA1";
        int digits = 6, period = 30;
        string raw = seed;
        if (seed.StartsWith("otpauth://", StringComparison.OrdinalIgnoreCase))
        {
            if (!seed.StartsWith("otpauth://totp/", StringComparison.OrdinalIgnoreCase))
            {
                throw new ArgumentException("an otpauth URI must be otpauth://totp/… (HOTP isn't supported)");
            }
            var q = QueryOf(seed);
            raw = q.GetValueOrDefault("secret", "");
            if (raw.Length == 0)
            {
                throw new ArgumentException("an otpauth URI needs ?secret=");
            }
            if (q.TryGetValue("algorithm", out var a) && a.Length > 0)
            {
                alg = a.ToUpperInvariant();
                if (alg is not ("SHA1" or "SHA256" or "SHA512"))
                {
                    throw new ArgumentException("algorithm must be SHA1, SHA256 or SHA512");
                }
            }
            if (q.TryGetValue("digits", out var d) && d.Length > 0 && (!int.TryParse(d, NumberStyles.None, CultureInfo.InvariantCulture, out digits) || digits < 6 || digits > 8))
            {
                throw new ArgumentException("digits must be 6–8");
            }
            if (q.TryGetValue("period", out var p) && p.Length > 0 && (!int.TryParse(p, NumberStyles.None, CultureInfo.InvariantCulture, out period) || period < 15 || period > 120))
            {
                throw new ArgumentException("period must be 15–120 seconds");
            }
        }
        byte[] secret = Base32(raw);
        if (secret.Length < 10 || secret.Length > 128)
        {
            throw new ArgumentException("a TOTP secret is 16–205 base32 characters (80–1024 bits)");
        }
        long step = (at ?? DateTimeOffset.UtcNow).ToUnixTimeSeconds() / period;
        var counter = new byte[8];
        System.Buffers.Binary.BinaryPrimitives.WriteInt64BigEndian(counter, step);
        byte[] h = alg switch
        {
            "SHA256" => HMACSHA256.HashData(secret, counter),
            "SHA512" => HMACSHA512.HashData(secret, counter),
            _ => HMACSHA1.HashData(secret, counter),
        };
        CryptographicOperations.ZeroMemory(secret);
        int o = h[^1] & 0x0f;
        int n = ((h[o] & 0x7f) << 24) | (h[o + 1] << 16) | (h[o + 2] << 8) | h[o + 3];
        int mod = digits switch { 6 => 1_000_000, 7 => 10_000_000, _ => 100_000_000 };
        string code = (n % mod).ToString(CultureInfo.InvariantCulture).PadLeft(digits, '0');
        return new Totp(code, DateTimeOffset.FromUnixTimeSeconds((step + 1) * period), period);
    }

    /// <summary>An otpauth URI's query (up to a <c>#</c>), each name and value unescaped.</summary>
    private static Dictionary<string, string> QueryOf(string uri)
    {
        var q = new Dictionary<string, string>(StringComparer.Ordinal);
        int start = uri.IndexOf('?');
        if (start < 0)
        {
            return q;
        }
        int end = uri.IndexOf('#', start);
        foreach (var part in uri[(start + 1)..(end < 0 ? uri.Length : end)].Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            int eq = part.IndexOf('=');
            string name = Unescape(eq < 0 ? part : part[..eq]), value = eq < 0 ? "" : Unescape(part[(eq + 1)..]);
            q.TryAdd(name, value); // the first one counts, as Go's url.Values.Get
        }
        return q;
    }

    private static string Unescape(string s)
    {
        for (int i = s.IndexOf('%'); i >= 0; i = s.IndexOf('%', i + 1))
        {
            if (i + 2 >= s.Length || !Uri.IsHexDigit(s[i + 1]) || !Uri.IsHexDigit(s[i + 2]))
            {
                throw new ArgumentException("an otpauth URI's query is badly escaped");
            }
        }
        return Uri.UnescapeDataString(s.Replace('+', ' '));
    }

    private static byte[] Base32(string s)
    {
        const string Alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        var out_ = new List<byte>(s.Length * 5 / 8);
        int buf = 0, bits = 0;
        foreach (char c in s.Replace(" ", "").TrimEnd('=').ToUpperInvariant())
        {
            int v = Alphabet.IndexOf(c);
            if (v < 0)
            {
                throw new ArgumentException("a TOTP seed is an otpauth://totp/ URI or base32");
            }
            buf = ((buf << 5) | v) & 0xffff;
            bits += 5;
            if (bits >= 8)
            {
                bits -= 8;
                out_.Add((byte)(buf >> bits));
            }
        }
        return out_.ToArray();
    }

    /// <summary>Says when it expires, never the code.</summary>
    public override string ToString() => $"Totp {{ ExpiresAt = {ExpiresAt:O}, Period = {Period} }}";
}
