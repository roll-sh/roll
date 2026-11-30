package sh.roll.secrets;

import java.net.URLDecoder;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.time.Instant;
import java.util.Locale;
import java.util.Map;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/**
 * A TOTP key's one-time code (docs/secrets.md, "TOTP keys") and when it stops being valid
 * ({@code expiresAt}, Unix milliseconds: the end of the code's step); {@code period} is how many
 * seconds each code is valid for. The code is a credential: don't log it.
 */
public record Totp(String code, long expiresAt, int period) {
    private static final String BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

    static Totp of(Map<String, Object> o) {
        return new Totp(Json.str(o, "code"), Json.num(o, "expires_at"), (int) Json.num(o, "period"));
    }

    /** {@link #at(String, Instant)} now. */
    public static Totp at(String seed) {
        return at(seed, Instant.now());
    }

    /**
     * The code of {@code seed} at {@code time}, as the server computes it (RFC 6238), for a seed a
     * sealed resolve already gave: no request. A seed is an {@code otpauth://totp/…} URI (its
     * {@code algorithm} SHA1, SHA256 or SHA512, {@code digits} 6–8, {@code period} 15–120 s) or
     * bare base32 (SHA1, 6 digits, 30 s).
     *
     * @throws IllegalArgumentException when the seed isn't one; the message never quotes it
     */
    public static Totp at(String seed, Instant time) {
        String s = seed.trim();
        String alg = "HmacSHA1";
        int digits = 6;
        int period = 30;
        String raw = s;
        if (s.regionMatches(true, 0, "otpauth://", 0, 10)) {
            if (!s.regionMatches(true, 0, "otpauth://totp/", 0, 15)) {
                throw new IllegalArgumentException("an otpauth URI must be otpauth://totp/… (HOTP isn't supported)");
            }
            int q = s.indexOf('?');
            String query = q < 0 ? "" : s.substring(q + 1);
            int hash = query.indexOf('#');
            if (hash >= 0) {
                query = query.substring(0, hash);
            }
            raw = param(query, "secret");
            if (raw == null || raw.isEmpty()) {
                throw new IllegalArgumentException("an otpauth URI needs ?secret=");
            }
            String a = param(query, "algorithm");
            if (a != null && !a.isEmpty()) {
                switch (a.toUpperCase(Locale.ROOT)) {
                    case "SHA1":
                        break;
                    case "SHA256":
                        alg = "HmacSHA256";
                        break;
                    case "SHA512":
                        alg = "HmacSHA512";
                        break;
                    default:
                        throw new IllegalArgumentException("algorithm must be SHA1, SHA256 or SHA512");
                }
            }
            digits = number(param(query, "digits"), 6, 6, 8, "digits must be 6–8");
            period = number(param(query, "period"), 30, 15, 120, "period must be 15–120 seconds");
        }
        byte[] secret = base32(raw);
        if (secret.length < 10 || secret.length > 128) {
            throw new IllegalArgumentException("a TOTP secret is 16–205 base32 characters (80–1024 bits)");
        }
        long step = Math.floorDiv(time.getEpochSecond(), period);
        byte[] h;
        try {
            Mac mac = Mac.getInstance(alg);
            mac.init(new SecretKeySpec(secret, alg));
            h = mac.doFinal(ByteBuffer.allocate(8).putLong(step).array());
        } catch (GeneralSecurityException e) {
            throw new IllegalStateException(alg + " isn't available", e);
        } finally {
            java.util.Arrays.fill(secret, (byte) 0);
        }
        int o = h[h.length - 1] & 0x0f;
        int n = ((h[o] & 0x7f) << 24) | ((h[o + 1] & 0xff) << 16) | ((h[o + 2] & 0xff) << 8) | (h[o + 3] & 0xff);
        int mod = (int) Math.pow(10, digits);
        String code = String.format(Locale.ROOT, "%0" + digits + "d", n % mod);
        return new Totp(code, (step + 1) * period * 1000L, period);
    }

    /** The first {@code name} in a query, decoded; null when it's not there. */
    private static String param(String query, String name) {
        for (String part : query.split("&")) {
            int eq = part.indexOf('=');
            String k = eq < 0 ? part : part.substring(0, eq);
            try {
                if (URLDecoder.decode(k, StandardCharsets.UTF_8).equals(name)) {
                    return eq < 0 ? "" : URLDecoder.decode(part.substring(eq + 1), StandardCharsets.UTF_8);
                }
            } catch (IllegalArgumentException e) {
                throw new IllegalArgumentException("an otpauth URI's query is badly escaped");
            }
        }
        return null;
    }

    private static int number(String v, int otherwise, int min, int max, String problem) {
        if (v == null || v.isEmpty()) {
            return otherwise;
        }
        try {
            int n = Integer.parseInt(v);
            if (n >= min && n <= max) {
                return n;
            }
        } catch (NumberFormatException e) {
            // the problem says it
        }
        throw new IllegalArgumentException(problem);
    }

    private static byte[] base32(String s) {
        String t = s.replace(" ", "").replaceAll("=+$", "").toUpperCase(Locale.ROOT);
        ByteBuffer out = ByteBuffer.allocate(t.length() * 5 / 8);
        int buf = 0;
        int bits = 0;
        for (int i = 0; i < t.length(); i++) {
            int v = BASE32.indexOf(t.charAt(i));
            if (v < 0) {
                throw new IllegalArgumentException("a TOTP seed is an otpauth://totp/ URI or base32");
            }
            buf = ((buf << 5) | v) & 0xffff;
            bits += 5;
            if (bits >= 8) {
                bits -= 8;
                out.put((byte) (buf >> bits));
            }
        }
        byte[] b = new byte[out.position()];
        out.flip().get(b);
        return b;
    }

    @Override
    public String toString() {
        return "Totp{expiresAt=" + expiresAt + ", period=" + period + "}";
    }
}
