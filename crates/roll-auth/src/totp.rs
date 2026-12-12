//! TOTP (RFC 6238: 30 s steps, 6 digits): seeds, codes, Base32 and QR codes, for every second
//! factor roll has (storage's virtual MFA devices, accounts' authenticator apps). Callers keep the
//! last accepted step so a code is used once, and count wrong codes durably.
//!
//! The HMAC is SHA-1 (RFC 6238's default, what an ordinary build has always made) or SHA-256 (what
//! a FIPS build makes, since it refuses SHA-1's MAC: docs/secrets.md, "A FIPS build"). A seed is
//! kept with its algorithm ([`keep`], [`kept`]): `sha256:` before the Base32, bare for SHA-1. A
//! FIPS build accepts no code of a SHA-1 seed: its person sets the app up again.

/// Seconds per step.
pub const STEP_S: i64 = 30;
/// Steps either side of now a code may come from.
const DRIFT: i64 = 1;
/// How far back two consecutive codes may be (AWS resynchronizes over a few minutes too).
const ENABLE_WINDOW: i64 = 10;

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    let (mut buf, mut bits) = (0u64, 0u32);
    for &b in data {
        buf = (buf << 8) | b as u64;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut buf, mut bits) = (0u64, 0u32);
    for c in s.trim().trim_end_matches('=').bytes() {
        let v = B32.iter().position(|x| *x == c.to_ascii_uppercase())? as u64;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// A new seed, Base32.
pub fn new_seed() -> String {
    let mut b = [0u8; 20];
    getrandom::fill(&mut b).expect("os randomness");
    base32_encode(&b)
}

/// A seed's HMAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Sha1,
    Sha256,
}

impl Algorithm {
    /// What a new seed uses: SHA-1, or SHA-256 in a FIPS build.
    pub const NEW: Algorithm = if roll_crypto::FIPS { Algorithm::Sha256 } else { Algorithm::Sha1 };

    fn name(self) -> &'static str {
        match self {
            Algorithm::Sha1 => "SHA1",
            Algorithm::Sha256 => "SHA256",
        }
    }
}

/// A Base32 seed as kept, with its algorithm.
pub fn keep(seed: &str, alg: Algorithm) -> String {
    match alg {
        Algorithm::Sha1 => seed.to_string(),
        Algorithm::Sha256 => format!("sha256:{seed}"),
    }
}

/// A kept seed's algorithm and bytes.
pub fn kept(seed: &str) -> Option<(Algorithm, Vec<u8>)> {
    match seed.strip_prefix("sha256:") {
        Some(s) => Some((Algorithm::Sha256, base32_decode(s)?)),
        None => Some((Algorithm::Sha1, base32_decode(seed)?)),
    }
}

/// The 6-digit code of `step` of a new seed ([`Algorithm::NEW`]).
pub fn totp(seed: &[u8], step: i64) -> u32 {
    code(Algorithm::NEW, seed, step).expect("a new seed's algorithm is the build's")
}

/// The 6-digit code of `step`: `None` for SHA-1 in a FIPS build.
pub fn code(alg: Algorithm, seed: &[u8], step: i64) -> Option<u32> {
    let msg = (step as u64).to_be_bytes();
    let h: Vec<u8> = match alg {
        Algorithm::Sha1 => roll_crypto::legacy::hmac_sha1(roll_crypto::legacy::Protects::Totp, seed, &msg).ok()?.to_vec(),
        Algorithm::Sha256 => roll_crypto::hmac::sha256(seed, &msg).to_vec(),
    };
    let o = (h[h.len() - 1] & 0x0f) as usize;
    let n = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    Some(n % 1_000_000)
}

/// A 6-digit code as sent.
pub fn parse_code(code: &str) -> Option<u32> {
    let c = code.trim();
    (c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit())).then(|| c.parse().ok()).flatten()
}

/// The step `code` is the code of, within the drift around `now_s`.
pub fn step_of(alg: Algorithm, seed: &[u8], given: u32, now_s: i64) -> Option<i64> {
    let now = now_s.div_euclid(STEP_S);
    (now - DRIFT..=now + DRIFT).find(|s| code(alg, seed, *s) == Some(given))
}

/// The step of the second of two consecutive codes (`EnableMFADevice`), within the last few
/// minutes.
pub fn consecutive(alg: Algorithm, seed: &[u8], first: u32, second: u32, now_s: i64) -> Option<i64> {
    let now = now_s.div_euclid(STEP_S);
    (now - ENABLE_WINDOW..=now + DRIFT).find(|s| code(alg, seed, *s) == Some(first) && code(alg, seed, s + 1) == Some(second)).map(|s| s + 1)
}

/// `otpauth://` for authenticator apps: `label` (`issuer:account`) as shown, the Base32 seed.
pub fn otpauth_uri(issuer: &str, label: &str, seed: &str, alg: Algorithm) -> String {
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~@:".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    format!("otpauth://totp/{}?secret={seed}&issuer={}&algorithm={}&digits=6&period={STEP_S}", enc(label), enc(issuer), alg.name())
}

/// A QR code of `text` as a PNG (grayscale, 4 pixels per module, a 4-module quiet zone).
pub fn qr_png(text: &str) -> Option<Vec<u8>> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    const SCALE: usize = 4;
    const QUIET: usize = 4;
    let side = (width + 2 * QUIET) * SCALE;
    let mut raw = Vec::with_capacity(side * (side + 1));
    for y in 0..side {
        raw.push(0u8); // filter: none
        for x in 0..side {
            let (mx, my) = (x / SCALE, y / SCALE);
            let dark = mx >= QUIET && my >= QUIET && mx - QUIET < width && my - QUIET < width && colors[(my - QUIET) * width + (mx - QUIET)] == qrcode::Color::Dark;
            raw.push(if dark { 0 } else { 255 });
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut z, &raw).ok()?;
    let idat = z.finish().ok()?;
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(side as u32).to_be_bytes());
    ihdr.extend_from_slice(&(side as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]); // 8-bit grayscale, deflate, no interlace
    for (kind, data) in [(&b"IHDR"[..], &ihdr[..]), (b"IDAT", &idat), (b"IEND", &[])] {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32(&[kind, data].concat()).to_be_bytes());
    }
    Some(png)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codes are RFC 6238's (its vectors), seeds base32, a code is accepted within its drift and two
    /// codes must be consecutive, and the enrolment QR code is a PNG.
    #[test]
    fn codes_follow_rfc6238() {
        {
            // RFC 6238 appendix B, SHA-1 and SHA-256 (8 digits there; the last 6 are ours). A FIPS
            // build makes no SHA-1 code.
            let seed = b"12345678901234567890";
            for (t, want) in [(59, 94_287_082u32), (1_111_111_109, 7_081_804), (1_111_111_111, 14_050_471), (1_234_567_890, 89_005_924), (2_000_000_000, 69_279_037), (20_000_000_000, 65_353_130)] {
                assert_eq!(code(Algorithm::Sha1, seed, t / STEP_S), (!roll_crypto::FIPS).then_some(want % 1_000_000), "t = {t}");
            }
            let seed = b"12345678901234567890123456789012";
            for (t, want) in [(59, 46_119_246u32), (1_111_111_109, 68_084_774), (1_111_111_111, 67_062_674), (1_234_567_890, 91_819_424), (2_000_000_000, 90_698_825), (20_000_000_000, 77_737_706)] {
                assert_eq!(code(Algorithm::Sha256, seed, t / STEP_S), Some(want % 1_000_000), "t = {t}");
            }
            assert_eq!(kept(&keep("MZXW6YTBOI", Algorithm::Sha256)), Some((Algorithm::Sha256, b"foobar".to_vec())));
            assert_eq!(kept("MZXW6YTBOI"), Some((Algorithm::Sha1, b"foobar".to_vec())));
        }
        {
            assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
            assert_eq!(base32_decode("MZXW6YTBOI").unwrap(), b"foobar");
            assert_eq!(base32_decode("mzxw6ytboi======").unwrap(), b"foobar");
            assert!(base32_decode("not base32!").is_none());
            let s = new_seed();
            assert_eq!(s.len(), 32);
            assert_eq!(base32_decode(&s).unwrap().len(), 20);
        }
        {
            let seed = b"12345678901234567890";
            let now = 1_700_000_000;
            let step = now / STEP_S;
            let a = Algorithm::NEW;
            assert_eq!(step_of(a, seed, totp(seed, step), now), Some(step));
            assert_eq!(step_of(a, seed, totp(seed, step - 1), now), Some(step - 1));
            assert_eq!(step_of(a, seed, totp(seed, step - 3), now), None, "too old");
            assert_eq!(consecutive(a, seed, totp(seed, step - 2), totp(seed, step - 1), now), Some(step - 1));
            assert_eq!(consecutive(a, seed, totp(seed, step - 2), totp(seed, step), now), None, "not consecutive");
            assert_eq!(parse_code("012345"), Some(12345));
            assert_eq!(parse_code("12345"), None);
            assert_eq!(parse_code("12345a"), None);
        }
        {
            let png = qr_png(&otpauth_uri("roll", "roll:alice", &new_seed(), Algorithm::NEW)).unwrap();
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert!(png.ends_with(&[0xAE, 0x42, 0x60, 0x82]), "IEND's CRC");
            assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        }
    }

}
