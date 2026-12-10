package sh.roll.secrets;

import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.AlgorithmParameters;
import java.security.KeyFactory;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.PrivateKey;
import java.security.PublicKey;
import java.security.SecureRandom;
import java.security.interfaces.ECPublicKey;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.ECParameterSpec;
import java.security.spec.ECPoint;
import java.security.spec.ECPrivateKeySpec;
import java.security.spec.ECPublicKeySpec;
import java.security.spec.NamedParameterSpec;
import java.security.spec.XECPrivateKeySpec;
import java.security.spec.XECPublicKeySpec;
import java.util.Base64;
import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.Mac;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

/**
 * The key a sealed resolve is sealed to: X25519, or P-256 ({@code generate(true)}). Keep it in the
 * process: its public key ({@link #publicKey()}) is all the server needs.
 *
 * <p>A sealed box, as crates/roll-seal makes it: {@code v} 1 is {@code roll-seal-v1}, X25519
 * between a fresh key pair and the recipient's 32-byte key; {@code v} 2 is
 * {@code roll-seal-v2-p256}, ECDH on P-256 with the recipient's 65-byte uncompressed point (what a
 * FIPS build of rolld seals with). Both then take HKDF-SHA256 with salt {@code epk ‖ recipient}
 * and the format's name as info into an AES-256-GCM key, a random 12-byte nonce, and a context as
 * the associated data, so a box opens only for the purpose it was sealed for. Only the JDK's own
 * providers ({@code XDH}, {@code EC}/{@code ECDH}, {@code HmacSHA256}, {@code AES/GCM/NoPadding}).
 */
public final class SealKey {
    private static final byte[] INFO = "roll-seal-v1".getBytes(StandardCharsets.US_ASCII);
    private static final byte[] INFO_P256 = "roll-seal-v2-p256".getBytes(StandardCharsets.US_ASCII);
    private static final Base64.Encoder B64 = Base64.getUrlEncoder().withoutPadding();
    private static final Base64.Decoder UNB64 = Base64.getUrlDecoder();
    private static final SecureRandom RANDOM = new SecureRandom();

    private final PrivateKey key;
    private final byte[] pub;
    private final boolean p256;

    private SealKey(PrivateKey key, byte[] pub, boolean p256) {
        this.key = key;
        this.pub = pub;
        this.p256 = p256;
    }

    /**
     * A fresh key pair: with {@code p256}, a P-256 key ({@code roll-seal-v2-p256}, which a FIPS
     * build of rolld needs); X25519 otherwise.
     */
    public static SealKey generate(boolean p256) {
        if (!p256) {
            return generate();
        }
        try {
            KeyPairGenerator g = KeyPairGenerator.getInstance("EC");
            g.initialize(new ECGenParameterSpec("secp256r1"), RANDOM);
            KeyPair kp = g.generateKeyPair();
            return new SealKey(kp.getPrivate(), uncompressed(((ECPublicKey) kp.getPublic()).getW()), true);
        } catch (GeneralSecurityException e) {
            throw new IllegalStateException("the JDK has no P-256", e);
        }
    }

    /**
     * A P-256 key from its 32-byte scalar (big-endian) and its public key (base64url, the 65-byte
     * uncompressed point): the JDK can't derive one from the other, so the two are checked to
     * agree (the point's x is the scalar times the base point's).
     */
    public static SealKey fromP256(byte[] raw, String publicKey) {
        if (raw.length != 32) {
            throw new IllegalArgumentException("a P-256 private key is 32 bytes");
        }
        try {
            ECParameterSpec params = p256Params();
            PrivateKey k = KeyFactory.getInstance("EC").generatePrivate(new ECPrivateKeySpec(new BigInteger(1, raw), params));
            byte[] pub = UNB64.decode(publicKey);
            byte[] x = agreeEc(k, params.getGenerator());
            if (pub.length != 65 || pub[0] != 4 || !java.security.MessageDigest.isEqual(x, java.util.Arrays.copyOfRange(pub, 1, 33))) {
                throw new IllegalArgumentException("that public key isn't this P-256 key's");
            }
            // On the curve, or the JDK refuses it here.
            agreeEc(k, point(pub));
            return new SealKey(k, pub, true);
        } catch (GeneralSecurityException e) {
            throw new IllegalArgumentException("not a usable P-256 key", e);
        }
    }

    /** A fresh X25519 key pair. */
    public static SealKey generate() {
        // 32 random bytes are an X25519 private key (RFC 7748 clamps them), and one way in keeps
        // the public key's derivation the one the test vector checks.
        byte[] raw = new byte[32];
        RANDOM.nextBytes(raw);
        try {
            return fromPrivateBytes(raw);
        } finally {
            java.util.Arrays.fill(raw, (byte) 0);
        }
    }

    /** A key from its 32 raw bytes (RFC 7748's encoding, as the other clients and the server use). */
    public static SealKey fromPrivateBytes(byte[] raw) {
        if (raw.length != 32) {
            throw new IllegalArgumentException("an X25519 private key is 32 bytes");
        }
        try {
            PrivateKey k = KeyFactory.getInstance("XDH").generatePrivate(new XECPrivateKeySpec(NamedParameterSpec.X25519, raw.clone()));
            // The JDK can't give a private key's public one: it's the key agreed with the base point.
            return new SealKey(k, agree(k, BigInteger.valueOf(9)), false);
        } catch (GeneralSecurityException e) {
            throw new IllegalArgumentException("not a usable X25519 key", e);
        }
    }

    /** The base64url public key, what a sealed resolve's {@code seal_to} takes. */
    public String publicKey() {
        return B64.encodeToString(pub);
    }

    /**
     * Opens a box sealed to this key for {@code context}.
     *
     * @throws IllegalArgumentException when it doesn't open (another key, another context, changed)
     */
    public byte[] open(Sealed box, String context) {
        IllegalArgumentException fail = new IllegalArgumentException("the box doesn't open");
        if (box == null || box.v() != (p256 ? 2 : 1) || box.epk() == null || box.nonce() == null || box.ct() == null) {
            throw fail;
        }
        byte[] epk;
        byte[] nonce;
        byte[] ct;
        try {
            epk = UNB64.decode(box.epk());
            nonce = UNB64.decode(box.nonce());
            ct = UNB64.decode(box.ct());
        } catch (IllegalArgumentException e) {
            throw fail;
        }
        if (epk.length != (p256 ? 65 : 32) || nonce.length != 12 || ct.length < 16) {
            throw fail;
        }
        try {
            byte[] shared = p256 ? agreeEc(key, point(epk)) : agree(key, decode(epk));
            byte[] k = boxKey(shared, epk, pub, p256 ? INFO_P256 : INFO);
            Cipher gcm = Cipher.getInstance("AES/GCM/NoPadding");
            gcm.init(Cipher.DECRYPT_MODE, new SecretKeySpec(k, "AES"), new GCMParameterSpec(128, nonce));
            gcm.updateAAD(context.getBytes(StandardCharsets.UTF_8));
            return gcm.doFinal(ct);
        } catch (GeneralSecurityException | RuntimeException e) {
            throw fail;
        }
    }

    static byte[] agree(PrivateKey k, BigInteger u) throws GeneralSecurityException {
        PublicKey peer = KeyFactory.getInstance("XDH").generatePublic(new XECPublicKeySpec(NamedParameterSpec.X25519, u));
        KeyAgreement ka = KeyAgreement.getInstance("XDH");
        ka.init(k);
        ka.doPhase(peer, true);
        // The JDK refuses an all-zero result (a small-order point) itself.
        return ka.generateSecret();
    }

    static ECParameterSpec p256Params() throws GeneralSecurityException {
        AlgorithmParameters a = AlgorithmParameters.getInstance("EC");
        a.init(new ECGenParameterSpec("secp256r1"));
        return a.getParameterSpec(ECParameterSpec.class);
    }

    /** A 65-byte uncompressed point as the JDK's. */
    static ECPoint point(byte[] raw) {
        if (raw.length != 65 || raw[0] != 4) {
            throw new IllegalArgumentException("not an uncompressed P-256 point");
        }
        return new ECPoint(new BigInteger(1, java.util.Arrays.copyOfRange(raw, 1, 33)), new BigInteger(1, java.util.Arrays.copyOfRange(raw, 33, 65)));
    }

    static byte[] uncompressed(ECPoint w) {
        byte[] out = new byte[65];
        out[0] = 4;
        fixed(w.getAffineX(), out, 1);
        fixed(w.getAffineY(), out, 33);
        return out;
    }

    private static void fixed(BigInteger n, byte[] out, int at) {
        byte[] b = n.toByteArray();
        int len = Math.min(b.length, 32);
        System.arraycopy(b, b.length - len, out, at + 32 - len, len);
    }

    /** ECDH on P-256: the shared x-coordinate, 32 bytes (the JDK checks the point is on the curve). */
    static byte[] agreeEc(PrivateKey k, ECPoint w) throws GeneralSecurityException {
        PublicKey peer = KeyFactory.getInstance("EC").generatePublic(new ECPublicKeySpec(w, p256Params()));
        KeyAgreement ka = KeyAgreement.getInstance("ECDH");
        ka.init(k);
        ka.doPhase(peer, true);
        return ka.generateSecret();
    }

    /** HKDF-SHA256 (RFC 5869) of the shared secret, salt epk ‖ recipient, info the format's name, 32 bytes. */
    static byte[] boxKey(byte[] shared, byte[] epk, byte[] recipient, byte[] info) throws GeneralSecurityException {
        boolean zero = true;
        for (byte b : shared) {
            zero &= b == 0;
        }
        if (zero) {
            throw new GeneralSecurityException("not a usable key");
        }
        byte[] salt = new byte[epk.length + recipient.length];
        System.arraycopy(epk, 0, salt, 0, epk.length);
        System.arraycopy(recipient, 0, salt, epk.length, recipient.length);
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(salt, "HmacSHA256"));
        byte[] prk = mac.doFinal(shared);
        mac.init(new SecretKeySpec(prk, "HmacSHA256"));
        mac.update(info);
        mac.update((byte) 1);
        return mac.doFinal(); // one block: exactly the 32 bytes needed
    }

    /** RFC 7748's decoding: little-endian, the top bit masked. */
    static BigInteger decode(byte[] le) {
        byte[] be = new byte[32];
        for (int i = 0; i < 32; i++) {
            be[i] = le[31 - i];
        }
        be[0] &= 0x7f;
        return new BigInteger(1, be);
    }

    @Override
    public String toString() {
        return "SealKey[" + publicKey() + "]";
    }
}
