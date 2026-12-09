using System.Security.Cryptography;
using System.Text;
using System.Text.Json.Serialization;

namespace Roll.Secrets;

/// <summary>
/// A sealed box, as crates/roll-seal makes it (see <see cref="SealKey"/>): the version (1:
/// <c>roll-seal-v1</c>, 2: <c>roll-seal-v2-p256</c>), the sender's ephemeral public key, the
/// 12-byte nonce and the AES-256-GCM ciphertext with its tag, each base64url without padding.
/// </summary>
public sealed record Sealed(
    [property: JsonPropertyName("v")] int V,
    [property: JsonPropertyName("epk")] string Epk,
    [property: JsonPropertyName("nonce")] string Nonce,
    [property: JsonPropertyName("ct")] string Ct)
{
    /// <summary>Names the version only.</summary>
    public override string ToString() => $"Sealed {{ V = {V} }}";
}

/// <summary>
/// The key a sealed resolve is sealed to: X25519, or P-256 (<c>Generate(p256: true)</c>). Keep it
/// in the process: its public key (<see cref="PublicKey"/>) is all the server needs.
/// </summary>
/// <remarks>
/// A sealed box: <c>v</c> 1 is <c>roll-seal-v1</c>, X25519 between a fresh key pair and the
/// recipient's 32-byte key; <c>v</c> 2 is <c>roll-seal-v2-p256</c>, ECDH on P-256 with the
/// recipient's 65-byte uncompressed point (what a FIPS build of rolld seals with). Both then take
/// HKDF-SHA256 with salt <c>epk ‖ recipient</c> and the format's name as info into an AES-256-GCM
/// key, a random 12-byte nonce, and a context as the associated data, so a box opens only for the
/// purpose it was sealed for. X25519 is this library's own (RFC 7748); P-256's ECDH, HKDF and
/// AES-GCM are .NET's.
/// </remarks>
public sealed class SealKey : IDisposable
{
    private static readonly byte[] Info = Encoding.ASCII.GetBytes("roll-seal-v1");
    private static readonly byte[] InfoP256 = Encoding.ASCII.GetBytes("roll-seal-v2-p256");

    private readonly byte[] _private;
    private readonly byte[] _public;
    private readonly ECDiffieHellman? _p256;
    private volatile bool _disposed;

    private SealKey(byte[] raw)
    {
        _private = raw;
        _public = X25519.PublicKey(raw);
    }

    private SealKey(ECDiffieHellman p256)
    {
        _p256 = p256;
        _private = Array.Empty<byte>();
        var q = p256.ExportParameters(false).Q;
        _public = [4, .. q.X!, .. q.Y!];
    }

    /// <summary>A fresh X25519 key pair.</summary>
    public static SealKey Generate() => new(RandomNumberGenerator.GetBytes(32));

    /// <summary>
    /// A fresh key pair: with <paramref name="p256"/>, a P-256 key (<c>roll-seal-v2-p256</c>, which a
    /// FIPS build of rolld needs); X25519 otherwise.
    /// </summary>
    public static SealKey Generate(bool p256) => p256 ? new(ECDiffieHellman.Create(ECCurve.NamedCurves.nistP256)) : Generate();

    /// <summary>
    /// A P-256 key from its 32-byte scalar (big-endian) and its public key (base64url, the 65-byte
    /// uncompressed point), as the Java client takes one; .NET checks that the two agree.
    /// </summary>
    public static SealKey FromP256(ReadOnlySpan<byte> raw, string publicKey)
    {
        if (raw.Length != 32)
        {
            throw new ArgumentException("a P-256 private key is 32 bytes", nameof(raw));
        }
        byte[] q;
        try
        {
            q = B64.Decode(publicKey);
        }
        catch (FormatException)
        {
            throw new ArgumentException("the public key isn't base64url", nameof(publicKey));
        }
        if (q.Length != 65 || q[0] != 4)
        {
            throw new ArgumentException("the public key isn't a 65-byte uncompressed P-256 point", nameof(publicKey));
        }
        var d = raw.ToArray();
        try
        {
            var p = new ECParameters { Curve = ECCurve.NamedCurves.nistP256, D = d, Q = new ECPoint { X = q[1..33], Y = q[33..] } };
            var k = ECDiffieHellman.Create();
            try
            {
                k.ImportParameters(p);
            }
            catch (CryptographicException e)
            {
                k.Dispose();
                throw new ArgumentException("that public key isn't this P-256 key's", nameof(publicKey), e);
            }
            return new SealKey(k);
        }
        finally
        {
            CryptographicOperations.ZeroMemory(d);
        }
    }

    /// <summary>A key from its 32 raw bytes (RFC 7748's encoding, as the other clients and the server use).</summary>
    public static SealKey FromPrivateBytes(ReadOnlySpan<byte> raw)
    {
        if (raw.Length != 32)
        {
            throw new ArgumentException("an X25519 private key is 32 bytes", nameof(raw));
        }
        return new SealKey(raw.ToArray());
    }

    /// <summary>The base64url public key, what a sealed resolve's <c>seal_to</c> takes.</summary>
    public string PublicKey => B64.Encode(_public);

    /// <summary>Opens a box sealed to this key for <paramref name="context"/>.</summary>
    /// <exception cref="CryptographicException">It doesn't open (another key, another context, changed).</exception>
    /// <exception cref="ObjectDisposedException">The key was disposed (its private half is gone).</exception>
    public byte[] Open(Sealed box, string context)
    {
        // Disposing zeroes the key, and a zero key opens a box anyone could have made.
        ObjectDisposedException.ThrowIf(_disposed, this);
        var fail = new CryptographicException("the box doesn't open");
        bool p256 = _p256 is not null;
        if (box is null || box.V != (p256 ? 2 : 1) || box.Epk is null || box.Nonce is null || box.Ct is null)
        {
            throw fail;
        }
        byte[] epk, nonce, ct;
        try
        {
            epk = B64.Decode(box.Epk);
            nonce = B64.Decode(box.Nonce);
            ct = B64.Decode(box.Ct);
        }
        catch (FormatException)
        {
            throw fail;
        }
        if (epk.Length != (p256 ? 65 : 32) || nonce.Length != 12 || ct.Length < 16)
        {
            throw fail;
        }
        byte[] shared;
        try
        {
            shared = p256 ? Agree(_p256!, epk) : X25519.ScalarMult(_private, epk);
        }
        catch (CryptographicException)
        {
            throw fail;
        }
        byte[]? key = null;
        try
        {
            key = BoxKey(shared, epk, _public, p256 ? InfoP256 : Info);
            if (key is null)
            {
                throw fail;
            }
            var plain = new byte[ct.Length - 16];
            using var gcm = new AesGcm(key, 16);
            gcm.Decrypt(nonce, ct.AsSpan(0, ct.Length - 16), ct.AsSpan(ct.Length - 16), plain, Encoding.UTF8.GetBytes(context ?? ""));
            return plain;
        }
        catch (CryptographicException)
        {
            throw fail;
        }
        finally
        {
            CryptographicOperations.ZeroMemory(shared);
            if (key is not null)
            {
                CryptographicOperations.ZeroMemory(key);
            }
        }
    }

    /// <summary>ECDH on P-256 with a 65-byte uncompressed point: the shared x-coordinate (.NET checks the point is on the curve).</summary>
    private static byte[] Agree(ECDiffieHellman k, byte[] epk)
    {
        if (epk[0] != 4)
        {
            throw new CryptographicException("not an uncompressed point");
        }
        using var peer = ECDiffieHellman.Create(new ECParameters { Curve = ECCurve.NamedCurves.nistP256, Q = new ECPoint { X = epk[1..33], Y = epk[33..] } });
        return k.DeriveRawSecretAgreement(peer.PublicKey);
    }

    /// <summary>HKDF-SHA256 of the shared secret, salt epk ‖ recipient, info the format's name, 32 bytes; null for an all-zero secret (a small-order point).</summary>
    internal static byte[]? BoxKey(byte[] shared, byte[] epk, byte[] recipient, byte[] info)
    {
        int bits = 0;
        foreach (var b in shared)
        {
            bits |= b;
        }
        if (bits == 0)
        {
            return null;
        }
        var salt = new byte[epk.Length + recipient.Length];
        epk.CopyTo(salt, 0);
        recipient.CopyTo(salt, epk.Length);
        return HKDF.DeriveKey(HashAlgorithmName.SHA256, shared, 32, salt, info);
    }

    /// <summary>Forgets the private key: <see cref="Open"/> throws from then on.</summary>
    public void Dispose()
    {
        _disposed = true;
        CryptographicOperations.ZeroMemory(_private);
        _p256?.Dispose();
    }

    /// <summary>Names the public key only.</summary>
    public override string ToString() => $"SealKey {{ {PublicKey} }}";
}

internal static class B64
{
    public static string Encode(ReadOnlySpan<byte> b) => Convert.ToBase64String(b).TrimEnd('=').Replace('+', '-').Replace('/', '_');

    public static byte[] Decode(string s)
    {
        if (s.Contains('+') || s.Contains('/') || s.Contains('='))
        {
            throw new FormatException("not base64url");
        }
        string t = s.Replace('-', '+').Replace('_', '/');
        return Convert.FromBase64String(t + new string('=', (4 - t.Length % 4) % 4));
    }
}
