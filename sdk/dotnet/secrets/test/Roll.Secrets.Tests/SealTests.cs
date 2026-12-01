using System.Security.Cryptography;
using System.Text;

namespace Roll.Secrets.Tests;

public class SealTests
{
    // A box sealed by @roll/secrets' sealTo (the same box as the server's seal_to), with a fixed
    // key: the same vector as sdk/go/secrets, sdk/python/roll_secrets and sdk/java/secrets.
    internal const string VectorKey = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
    internal const string VectorContext = "roll-secrets:prj_a:production:app:web";
    internal static readonly Sealed VectorBox = new(1, "aAGjVaESpknkSH_uG48K1a_unnp97Gh4uRwOYWrjHkk", "yct4_uAUdnUKxskR",
        "-UbR7dzvRmoXgBHnbyoW00qyGY07tIB_0vx6VrXQhPPRNns7PU3irIJq5M5Xjto");

    // Sealed by rolld itself (crates/roll-secrets/src/crypto.rs `seal_to`, through POST …/resolve
    // with `seal_to`) to the same key: the vector of @roll/secrets' test/seal.test.ts.
    private const string RolldContext = "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web";
    private static readonly Sealed RolldBox = new(1, "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU", "ksbfrm7uIhUUg1Fd",
        "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU");

    internal static SealKey Vector() => SealKey.FromPrivateBytes(B64.Decode(VectorKey));

    [Fact]
    public void ABoxSealedByRollOpensOnlyForItsContext()
    {
        using var k = Vector();
        Assert.Equal("{\"DB_URL\":\"postgres://db/shop\"}", Encoding.UTF8.GetString(k.Open(VectorBox, VectorContext)));
        Assert.Throws<CryptographicException>(() => k.Open(VectorBox, "roll-secrets:prj_a:staging:app:web"));
        Assert.Throws<CryptographicException>(() => k.Open(VectorBox with { Ct = VectorBox.Ct[..^2] + "AA" }, VectorContext));
        using var other = SealKey.Generate();
        Assert.Throws<CryptographicException>(() => other.Open(VectorBox, VectorContext));
        Assert.Equal("{\"DATABASE_URL\":\"postgres://app:hunter2@db/main\"}", Encoding.UTF8.GetString(k.Open(RolldBox, RolldContext)));
        Assert.Throws<CryptographicException>(() => k.Open(RolldBox, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api"));
        Assert.Throws<CryptographicException>(() => other.Open(RolldBox, RolldContext));
        // The public key seal_to sends, as Node's own X25519 derives it from the vector's key.
        Assert.Equal("B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw", k.PublicKey);
        Assert.DoesNotContain(VectorKey, k.ToString());
        // A disposed key is zeros, which would open a box anyone could make: it refuses instead.
        k.Dispose();
        Assert.Throws<ObjectDisposedException>(() => k.Open(VectorBox, VectorContext));
    }

    // RFC 7748, section 5.2: two single multiplications, and the iterated vector's first step (its
    // 1,000 steps took 7 s of this suite; the DH vectors and the sealed box cover the rest).
    [Theory]
    [InlineData("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4", "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c", "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552")]
    [InlineData("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d", "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493", "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957")]
    [InlineData("0900000000000000000000000000000000000000000000000000000000000000", "0900000000000000000000000000000000000000000000000000000000000000", "422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")]
    public void X25519MatchesRfc7748(string scalar, string u, string output)
    {
        Assert.Equal(output, Convert.ToHexString(X25519.ScalarMult(Convert.FromHexString(scalar), Convert.FromHexString(u))).ToLowerInvariant());
    }

    // RFC 7748, section 6.1: Alice's and Bob's public keys and the secret they share.
    [Fact]
    public void X25519DiffieHellmanMatchesRfc7748()
    {
        var a = Convert.FromHexString("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        var b = Convert.FromHexString("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        var aPub = X25519.PublicKey(a);
        var bPub = X25519.PublicKey(b);
        Assert.Equal("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a", Convert.ToHexString(aPub).ToLowerInvariant());
        Assert.Equal("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f", Convert.ToHexString(bPub).ToLowerInvariant());
        const string shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        Assert.Equal(shared, Convert.ToHexString(X25519.ScalarMult(a, bPub)).ToLowerInvariant());
        Assert.Equal(shared, Convert.ToHexString(X25519.ScalarMult(b, aPub)).ToLowerInvariant());
    }

    [Fact]
    public void ABoxFromASmallOrderKeyDoesNotOpen()
    {
        // u = 0 is a point of small order: the shared secret is all zeros, which must be refused.
        using var k = Vector();
        var box = VectorBox with { Epk = B64.Encode(new byte[32]) };
        Assert.Throws<CryptographicException>(() => k.Open(box, VectorContext));
    }
}
