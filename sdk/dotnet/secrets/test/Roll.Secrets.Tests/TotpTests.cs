using System.Text;

namespace Roll.Secrets.Tests;

public class TotpTests
{
    private static string Base32(string s)
    {
        var bits = new StringBuilder();
        foreach (byte b in Encoding.ASCII.GetBytes(s))
        {
            bits.Append(Convert.ToString(b, 2).PadLeft(8, '0'));
        }
        var out_ = new StringBuilder();
        for (int i = 0; i < bits.Length; i += 5)
        {
            out_.Append("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[Convert.ToInt32(bits.ToString(i, Math.Min(5, bits.Length - i)).PadRight(5, '0'), 2)]);
        }
        return out_.ToString();
    }

    [Fact]
    public void CodesMatchRfc6238ForSha1Sha256AndSha512()
    {
        // RFC 6238, Appendix B: each algorithm's own test seed, 8 digits, 30 s steps.
        var seeds = new[] { ("SHA1", "12345678901234567890"), ("SHA256", "12345678901234567890123456789012"), ("SHA512", string.Concat(Enumerable.Repeat("1234567890", 6)) + "1234") };
        var vectors = new (long At, string[] Codes)[]
        {
            (59, new[] { "94287082", "46119246", "90693936" }),
            (1111111109, new[] { "07081804", "68084774", "25091201" }),
            (1234567890, new[] { "89005924", "91819424", "93441116" }),
            (20000000000, new[] { "65353130", "77737706", "47863826" }),
        };
        for (int i = 0; i < seeds.Length; i++)
        {
            var (alg, seed) = seeds[i];
            string uri = $"otpauth://totp/roll:test?secret={Base32(seed)}&algorithm={alg}&digits=8";
            foreach (var (at, codes) in vectors)
            {
                Assert.Equal(codes[i], Totp.At(uri, DateTimeOffset.FromUnixTimeSeconds(at)).Code);
            }
        }
        // Bare base32: SHA1, 6 digits, 30 s.
        var bare = Totp.At("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", DateTimeOffset.FromUnixTimeMilliseconds(59_500));
        Assert.Equal(("287082", 60_000L, 30), (bare.Code, bare.ExpiresAt.ToUnixTimeMilliseconds(), bare.Period));
        Assert.DoesNotContain("287082", bare.ToString());
        var e = Assert.Throws<ArgumentException>(() => Totp.At("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9"));
        Assert.Equal("digits must be 6–8", e.Message);
    }
}
