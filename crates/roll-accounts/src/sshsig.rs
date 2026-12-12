//! OpenSSH's signatures of data (`ssh-keygen -Y sign`, PROTOCOL.sshsig), verified: how a person
//! proves they hold the private half of an SSH key they add (docs/accounts.md, "SSH keys").
//!
//! The armored `-----BEGIN SSH SIGNATURE-----` blob is `"SSHSIG"`, version 1, the signer's public
//! key, the namespace, a reserved string, the hash algorithm (`sha256` or `sha512`) and the
//! signature, which is over `"SSHSIG"`, the namespace, the reserved string, the hash algorithm and
//! the message's digest. Every length is checked against the bytes present before it's used, and
//! nothing is allocated from one. Errors name what's wrong, never the input.
//!
//! Hardware keys (`sk-ssh-ed25519@openssh.com`, `sk-ecdsa-sha2-nistp256@openssh.com`) sign as
//! OpenSSH's PROTOCOL.u2f says: their public key ends with an application string (`ssh:` by
//! default), their signature is followed by a flags byte and a counter, and what they sign is
//! `SHA-256(application) ‖ flags ‖ counter ‖ SHA-256(data)`. A signature whose user-presence flag
//! is off (the key wasn't touched) is refused, as `ssh-keygen -Y verify` and sshd refuse it.

use base64::Engine as _;
use roll_crypto::ring::signature as sig;

/// The namespace roll's challenges are signed in (`ssh-keygen -n roll-ssh-key`): a signature made
/// for anything else (git commits, `file`) never proves a key here.
pub const NAMESPACE: &str = "roll-ssh-key";

/// Armored signatures past this are refused before they're read (an RSA-8192 one is under 3 KiB).
const MAX_ARMORED: usize = 16 << 10;

/// The message's digests, as roll keeps them for a challenge (it never keeps the nonce itself).
pub struct Digests {
    pub sha256: [u8; 32],
    pub sha512: [u8; 64],
}

impl Digests {
    pub fn of(message: &[u8]) -> Digests {
        use roll_crypto::sha2::Digest as _;
        Digests { sha256: roll_crypto::sha2::Sha256::digest(message).into(), sha512: roll_crypto::sha2::Sha512::digest(message).into() }
    }
}

/// Reads SSH wire strings (uint32 length, then that many bytes) from a slice it never runs past.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()?;
        self.take(usize::try_from(n).ok()?)
    }

    fn done(&self) -> bool {
        self.0.is_empty()
    }
}

const MALFORMED: &str = "that isn't an SSH signature as `ssh-keygen -Y sign` writes it (-----BEGIN SSH SIGNATURE----- …)";

/// One parsed SSHSIG, borrowing from its decoded blob.
#[derive(Debug, PartialEq)]
pub struct SshSig<'a> {
    pub public_key: &'a [u8],
    pub namespace: &'a [u8],
    pub reserved: &'a [u8],
    pub hash: &'a [u8],
    pub signature: &'a [u8],
}

/// The armored text's blob.
pub fn dearmor(text: &str) -> Result<Vec<u8>, &'static str> {
    if text.len() > MAX_ARMORED {
        return Err(MALFORMED);
    }
    let body = text.trim().strip_prefix("-----BEGIN SSH SIGNATURE-----").and_then(|t| t.strip_suffix("-----END SSH SIGNATURE-----")).ok_or(MALFORMED)?;
    let b64: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| MALFORMED)
}

pub fn parse(blob: &[u8]) -> Result<SshSig<'_>, &'static str> {
    let mut r = Reader(blob);
    if r.take(6) != Some(b"SSHSIG") || r.u32() != Some(1) {
        return Err(MALFORMED);
    }
    let (Some(public_key), Some(namespace), Some(reserved), Some(hash), Some(signature)) = (r.string(), r.string(), r.string(), r.string(), r.string()) else {
        return Err(MALFORMED);
    };
    if !r.done() {
        return Err(MALFORMED);
    }
    Ok(SshSig { public_key, namespace, reserved, hash, signature })
}

const SK_ED25519: &[u8] = b"sk-ssh-ed25519@openssh.com";
const SK_ECDSA: &[u8] = b"sk-ecdsa-sha2-nistp256@openssh.com";
/// PROTOCOL.u2f's flag: the key was touched for this signature.
const USER_PRESENT: u8 = 0x01;

const DOESNT_VERIFY: &str = "the signature doesn't verify: sign the challenge's nonce, exactly, with this key";
const UNTOUCHED: &str = "the security key wasn't touched for this signature: sign again, and touch the key when it blinks";

/// Checks that `armored` is `key`'s (its wire blob, as the `.pub` line's base64 holds it)
/// signature in [`NAMESPACE`] over the message whose digests are `message`.
pub fn verify(armored: &str, key: &[u8], message: &Digests) -> Result<(), &'static str> {
    verify_in(armored, key, NAMESPACE, message)
}

fn verify_in(armored: &str, key: &[u8], namespace: &str, message: &Digests) -> Result<(), &'static str> {
    let blob = dearmor(armored)?;
    let s = parse(&blob)?;
    if s.public_key != key {
        return Err("the signature is by another key than the one being added: sign with this key's private half");
    }
    if s.namespace != namespace.as_bytes() {
        return Err("the signature is for another namespace: sign with `-n roll-ssh-key`");
    }
    let digest: &[u8] = match s.hash {
        b"sha512" => &message.sha512,
        b"sha256" => &message.sha256,
        _ => return Err("the signature's hash is neither sha512 nor sha256"),
    };
    let mut signed = Vec::with_capacity(6 + 4 * 4 + s.namespace.len() + s.reserved.len() + s.hash.len() + digest.len());
    signed.extend_from_slice(b"SSHSIG");
    for part in [s.namespace, s.reserved, s.hash, digest] {
        signed.extend_from_slice(&(part.len() as u32).to_be_bytes());
        signed.extend_from_slice(part);
    }
    check(key, s.signature, &signed)
}

/// `signature` (an SSH signature blob: its algorithm, then its bytes; a hardware key's flags and
/// counter after them) is `key`'s over `data`, and a hardware key was touched for it.
fn check(key: &[u8], signature: &[u8], data: &[u8]) -> Result<(), &'static str> {
    let (mut k, mut s) = (Reader(key), Reader(signature));
    let (Some(kind), Some(alg), Some(bytes)) = (k.string(), s.string(), s.string()) else { return Err(DOESNT_VERIFY) };
    if kind == SK_ED25519 || kind == SK_ECDSA {
        let Some(flags_counter) = s.take(5).filter(|_| s.done() && alg == kind) else { return Err(DOESNT_VERIFY) };
        if !check_sk(kind, k, bytes, flags_counter, data) {
            return Err(DOESNT_VERIFY);
        }
        return if flags_counter[0] & USER_PRESENT == 0 { Err(UNTOUCHED) } else { Ok(()) };
    }
    if s.done() && check_plain(kind, k, alg, bytes, data) { Ok(()) } else { Err(DOESNT_VERIFY) }
}

/// A hardware key's signature: `k` past its type (the key, then its application), `bytes` the
/// signature proper, `flags_counter` the five bytes after it.
fn check_sk(kind: &[u8], mut k: Reader<'_>, bytes: &[u8], flags_counter: &[u8], data: &[u8]) -> bool {
    use roll_crypto::sha2::Digest as _;
    let ed = kind == SK_ED25519;
    let public = if ed { k.string().filter(|p| p.len() == 32) } else { k.string().filter(|c| *c == b"nistp256").and_then(|_| k.string()) };
    let (Some(public), Some(application)) = (public, k.string()) else { return false };
    if !k.done() {
        return false;
    }
    let mut signed = [0u8; 32 + 5 + 32];
    signed[..32].copy_from_slice(&roll_crypto::sha2::Sha256::digest(application));
    signed[32..37].copy_from_slice(flags_counter);
    signed[37..].copy_from_slice(&roll_crypto::sha2::Sha256::digest(data));
    if ed {
        return sig::UnparsedPublicKey::new(&sig::ED25519, public).verify(&signed, bytes).is_ok();
    }
    let mut fixed = [0u8; 132];
    ecdsa_fixed(bytes, 32, &mut fixed) && sig::UnparsedPublicKey::new(&sig::ECDSA_P256_SHA256_FIXED, public).verify(&signed, &fixed[..64]).is_ok()
}

/// An ECDSA signature's two mpints, r and s, written fixed-width (`width` each) into `out`, as
/// ring and p521 take them.
fn ecdsa_fixed(bytes: &[u8], width: usize, out: &mut [u8; 132]) -> bool {
    let mut rs = Reader(bytes);
    let (Some(r), Some(sv)) = (rs.string(), rs.string()) else { return false };
    if !rs.done() {
        return false;
    }
    for (i, int) in [r, sv].into_iter().enumerate() {
        let int = unsigned(int);
        if int.len() > width {
            return false;
        }
        out[i * width + width - int.len()..(i + 1) * width].copy_from_slice(int);
    }
    true
}

/// A software key's signature: `k` past its type.
fn check_plain(kind: &[u8], mut k: Reader<'_>, alg: &[u8], bytes: &[u8], data: &[u8]) -> bool {
    match kind {
        b"ssh-ed25519" => {
            let Some(public) = k.string().filter(|p| p.len() == 32 && k.done()) else { return false };
            alg == kind && sig::UnparsedPublicKey::new(&sig::ED25519, public).verify(data, bytes).is_ok()
        }
        b"ssh-rsa" => {
            let (Some(e), Some(n)) = (k.string(), k.string()) else { return false };
            let scheme = match alg {
                b"rsa-sha2-512" => &sig::RSA_PKCS1_2048_8192_SHA512,
                b"rsa-sha2-256" => &sig::RSA_PKCS1_2048_8192_SHA256,
                // `ssh-rsa` signatures are SHA-1: OpenSSH refuses them for SSHSIG too.
                _ => return false,
            };
            k.done() && sig::RsaPublicKeyComponents { n: unsigned(n), e: unsigned(e) }.verify(scheme, data, bytes).is_ok()
        }
        b"ecdsa-sha2-nistp256" | b"ecdsa-sha2-nistp384" | b"ecdsa-sha2-nistp521" => {
            let (Some(curve), Some(point)) = (k.string(), k.string()) else { return false };
            if alg != kind || !k.done() || kind.strip_prefix(b"ecdsa-sha2-") != Some(curve) {
                return false;
            }
            let width = match curve {
                b"nistp256" => 32,
                b"nistp384" => 48,
                _ => 66,
            };
            let mut fixed = [0u8; 132];
            if !ecdsa_fixed(bytes, width, &mut fixed) {
                return false;
            }
            let fixed = &fixed[..2 * width];
            match curve {
                b"nistp256" => sig::UnparsedPublicKey::new(&sig::ECDSA_P256_SHA256_FIXED, point).verify(data, fixed).is_ok(),
                b"nistp384" => sig::UnparsedPublicKey::new(&sig::ECDSA_P384_SHA384_FIXED, point).verify(data, fixed).is_ok(),
                _ => {
                    use p521::ecdsa::signature::Verifier as _;
                    let (Ok(public), Ok(signature)) = (p521::ecdsa::VerifyingKey::from_sec1_bytes(point), p521::ecdsa::Signature::from_slice(fixed)) else { return false };
                    public.verify(data, &signature).is_ok()
                }
            }
        }
        _ => false,
    }
}

/// An mpint's magnitude without its leading zero bytes (ring wants none).
fn unsigned(int: &[u8]) -> &[u8] {
    &int[int.iter().position(|b| *b != 0).unwrap_or(int.len())..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(out: &mut Vec<u8>, part: &[u8]) {
        out.extend_from_slice(&(part.len() as u32).to_be_bytes());
        out.extend_from_slice(part);
    }

    fn armor(blob: &[u8]) -> String {
        format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", base64::engine::general_purpose::STANDARD.encode(blob))
    }

    /// An SSHSIG blob made in-process with an Ed25519 key, over `message` in `namespace`.
    fn ed25519_sig(seed: u8, namespace: &str, hash: &str, message: &[u8]) -> (Vec<u8>, Vec<u8>) {
        use roll_crypto::ring::signature::KeyPair as _;
        let pair = sig::Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let mut key = Vec::new();
        string(&mut key, b"ssh-ed25519");
        string(&mut key, pair.public_key().as_ref());
        let d = Digests::of(message);
        let digest: &[u8] = if hash == "sha256" { &d.sha256 } else { &d.sha512 };
        let mut signed = b"SSHSIG".to_vec();
        for part in [namespace.as_bytes(), b"", hash.as_bytes(), digest] {
            string(&mut signed, part);
        }
        let mut signature = Vec::new();
        string(&mut signature, b"ssh-ed25519");
        string(&mut signature, pair.sign(&signed).as_ref());
        let mut blob = b"SSHSIG".to_vec();
        blob.extend_from_slice(&1u32.to_be_bytes());
        for part in [&key[..], namespace.as_bytes(), b"", hash.as_bytes(), &signature] {
            string(&mut blob, part);
        }
        (key, blob)
    }

    #[test]
    fn signatures_by_the_key_in_roll_s_namespace_verify() {
        let message = Digests::of(b"nonce");
        for hash in ["sha512", "sha256"] {
            let (key, blob) = ed25519_sig(1, NAMESPACE, hash, b"nonce");
            assert_eq!(verify(&armor(&blob), &key, &message), Ok(()));
        }
        let (key, blob) = ed25519_sig(1, NAMESPACE, "sha512", b"nonce");
        // Another message, another key, another namespace, another hash.
        assert!(verify(&armor(&blob), &key, &Digests::of(b"other")).unwrap_err().contains("doesn't verify"));
        let (other, _) = ed25519_sig(2, NAMESPACE, "sha512", b"nonce");
        assert!(verify(&armor(&blob), &other, &message).unwrap_err().contains("another key"));
        let (_, git) = ed25519_sig(1, "git", "sha512", b"nonce");
        assert!(verify(&armor(&git), &key, &message).unwrap_err().contains("namespace"));
        let (_, md5) = ed25519_sig(1, NAMESPACE, "md5", b"nonce");
        assert!(verify(&armor(&md5), &key, &message).unwrap_err().contains("sha512"));
    }

    /// Real `ssh-keygen -Y sign -n roll-ssh-key` output (OpenSSH 10.0) for each key type roll takes,
    /// over the message `roll` (`tests/fixtures/sshsig.txt`), RSA with both hashes: what people's
    /// clients send.
    #[test]
    fn openssh_signatures_verify() {
        let message = Digests::of(b"roll");
        let vectors: Vec<_> = include_str!("../tests/fixtures/sshsig.txt").split("\n\n").skip(1).map(|v| v.split_once('\n').unwrap()).collect();
        assert_eq!(vectors.len(), 6);
        for (public, armored) in vectors {
            let key = base64::engine::general_purpose::STANDARD.decode(public.split(' ').nth(1).unwrap()).unwrap();
            assert_eq!(verify(armored, &key, &message), Ok(()), "{public}");
            assert!(verify(armored, &key, &Digests::of(b"rolls")).is_err(), "{public}");
        }
    }

    #[test]
    fn crafted_blobs_are_refused_without_reading_past_their_bytes() {
        let (key, blob) = ed25519_sig(1, NAMESPACE, "sha512", b"nonce");
        assert!(parse(&blob).is_ok());
        // Every truncation, and trailing bytes.
        for n in 0..blob.len() {
            assert_eq!(parse(&blob[..n]), Err(MALFORMED), "{n}");
        }
        assert_eq!(parse(&[&blob[..], b"x"].concat()), Err(MALFORMED));
        // A length past the bytes present (and the largest one) in the public key's place.
        for len in [blob.len() as u32, u32::MAX] {
            let mut big = blob[..10].to_vec();
            big.extend_from_slice(&len.to_be_bytes());
            big.extend_from_slice(&blob[14..]);
            assert_eq!(parse(&big), Err(MALFORMED));
        }
        // Another magic, another version.
        assert_eq!(parse(&[b"SSHSIX", &blob[6..]].concat()), Err(MALFORMED));
        assert_eq!(parse(&[&blob[..6], &2u32.to_be_bytes(), &blob[10..]].concat()), Err(MALFORMED));
        // Armor: missing lines, bad base64, too long.
        let armored = armor(&blob);
        assert_eq!(dearmor(armored.trim_start_matches("-----BEGIN SSH SIGNATURE-----")), Err(MALFORMED));
        assert_eq!(dearmor(&armored.replace('A', "!")), Err(MALFORMED));
        assert_eq!(dearmor(&format!("{armored}{}", " ".repeat(MAX_ARMORED))), Err(MALFORMED));
        // A signature whose inner lengths overrun: the key's, then the signature's own.
        let mut s = parse(&blob).unwrap();
        let short = &s.signature[..s.signature.len() - 1];
        s.signature = short;
        assert!(check(&key, s.signature, b"x").is_err());
        assert!(check(&key[..key.len() - 1], parse(&blob).unwrap().signature, b"x").is_err());
        // ECDSA's r longer than its curve's width.
        let mut ec_sig = Vec::new();
        string(&mut ec_sig, b"ecdsa-sha2-nistp256");
        let mut rs = Vec::new();
        string(&mut rs, &[1; 33]);
        string(&mut rs, &[1; 32]);
        string(&mut ec_sig, &rs);
        let mut ec_key = Vec::new();
        string(&mut ec_key, b"ecdsa-sha2-nistp256");
        string(&mut ec_key, b"nistp256");
        string(&mut ec_key, &[4; 65]);
        assert!(check(&ec_key, &ec_sig, b"x").is_err());
    }

    /// A hardware key's SSHSIG made in-process: `kind`'s key (Ed25519, or ECDSA P-256 from
    /// `pkcs8`) whose public key names `application`, signing as if its application were `signs_as`,
    /// with `flags` and counter 7, over `message` in roll's namespace.
    fn sk_sig(ed: bool, application: &str, signs_as: &str, flags: u8, message: &[u8]) -> (Vec<u8>, Vec<u8>) {
        use roll_crypto::ring::signature::KeyPair as _;
        use roll_crypto::sha2::Digest as _;
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let mut key = Vec::new();
        let digest = Digests::of(message).sha512;
        let mut data = b"SSHSIG".to_vec();
        for part in [NAMESPACE.as_bytes(), b"", b"sha512", &digest] {
            string(&mut data, part);
        }
        let mut signed = roll_crypto::sha2::Sha256::digest(signs_as).to_vec();
        signed.push(flags);
        signed.extend_from_slice(&7u32.to_be_bytes());
        signed.extend_from_slice(&roll_crypto::sha2::Sha256::digest(&data));
        let (kind, bytes): (&[u8], Vec<u8>) = if ed {
            let pair = sig::Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
            string(&mut key, SK_ED25519);
            string(&mut key, pair.public_key().as_ref());
            (SK_ED25519, pair.sign(&signed).as_ref().to_vec())
        } else {
            let pkcs8 = sig::EcdsaKeyPair::generate_pkcs8(&sig::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let pair = sig::EcdsaKeyPair::from_pkcs8(&sig::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
            string(&mut key, SK_ECDSA);
            string(&mut key, b"nistp256");
            string(&mut key, pair.public_key().as_ref());
            let fixed = pair.sign(&rng, &signed).unwrap();
            // As mpints: a leading zero when the top bit is set.
            let mut rs = Vec::new();
            for int in [&fixed.as_ref()[..32], &fixed.as_ref()[32..]] {
                string(&mut rs, &[&[0u8][..(int[0] >> 7) as usize], int].concat());
            }
            (SK_ECDSA, rs)
        };
        string(&mut key, application.as_bytes());
        let mut signature = Vec::new();
        string(&mut signature, kind);
        string(&mut signature, &bytes);
        signature.push(flags);
        signature.extend_from_slice(&7u32.to_be_bytes());
        let mut blob = b"SSHSIG".to_vec();
        blob.extend_from_slice(&1u32.to_be_bytes());
        for part in [&key[..], NAMESPACE.as_bytes(), b"", b"sha512", &signature] {
            string(&mut blob, part);
        }
        (key, blob)
    }

    /// Hardware keys (PROTOCOL.u2f): a signature verifies only if the key was touched (user
    /// presence; verification alone isn't presence), for the key's own application, and with its
    /// flags and counter intact; every truncation is refused without reading past its bytes.
    #[test]
    fn hardware_keys_verify_only_when_touched() {
        let message = Digests::of(b"nonce");
        for ed in [true, false] {
            for flags in [0x01, 0x05, 0x25] {
                let (key, blob) = sk_sig(ed, "ssh:", "ssh:", flags, b"nonce");
                assert_eq!(verify(&armor(&blob), &key, &message), Ok(()), "{ed} {flags}");
                assert_eq!(verify(&armor(&blob), &key, &Digests::of(b"other")), Err(DOESNT_VERIFY));
            }
            for flags in [0x00, 0x04] {
                let (key, blob) = sk_sig(ed, "ssh:", "ssh:", flags, b"nonce");
                assert_eq!(verify(&armor(&blob), &key, &message), Err(UNTOUCHED), "{ed} {flags}");
            }
            // Signed for another application than the key's.
            let (key, blob) = sk_sig(ed, "ssh:", "ssh:other", 0x01, b"nonce");
            assert_eq!(verify(&armor(&blob), &key, &message), Err(DOESNT_VERIFY));
            // The flags turned on after signing: they're signed.
            let (key, blob) = sk_sig(ed, "ssh:", "ssh:", 0x00, b"nonce");
            let s = parse(&blob).unwrap();
            let mut touched = s.signature.to_vec();
            touched[s.signature.len() - 5] = 0x01;
            assert_eq!(check(&key, &touched, b"x"), Err(DOESNT_VERIFY));
            // Every truncation of the signature and of the key; trailing bytes after the counter.
            let (key, blob) = sk_sig(ed, "ssh:", "ssh:", 0x01, b"nonce");
            let signature = parse(&blob).unwrap().signature;
            for n in 0..signature.len() {
                assert_eq!(check(&key, &signature[..n], b"x"), Err(DOESNT_VERIFY), "{ed} {n}");
            }
            for n in 0..key.len() {
                assert_eq!(check(&key[..n], signature, b"x"), Err(DOESNT_VERIFY), "{ed} {n}");
            }
            assert_eq!(check(&key, &[signature, b"x"].concat(), b"x"), Err(DOESNT_VERIFY));
        }
    }

    /// Published signatures by real security keys (RustCrypto's ssh-key tests, Apache-2.0/MIT):
    /// an Ed25519 one's SSHSIG over `testing` in the namespace `example`, and an ECDSA P-256 one's
    /// signature over `testing` as ssh-agent returns it. Both have user presence.
    #[test]
    fn published_hardware_key_signatures_verify() {
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        let ed_key = b64("AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAINSoElFleH+nN83FoLqqepJjN+y7Gs5lrn7qXjBqQZyuAAAABHNzaDo=");
        let ed_sig = "-----BEGIN SSH SIGNATURE-----
U1NIU0lHAAAAAQAAAEoAAAAac2stc3NoLWVkMjU1MTlAb3BlbnNzaC5jb20AAAAg1KgSUW
V4f6c3zcWguqp6kmM37LsazmWufupeMGpBnK4AAAAEc3NoOgAAAAdleGFtcGxlAAAAAAAA
AAZzaGE1MTIAAABnAAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAQC9WcLb5NG
XRdCOHinQIS/MxdnAx7SQMYnyOt5q4+huTWh/Zk/UvWhP+wXl/ikNPlDpgliRq6o3VyKqS
LLo9lQYBAAAACQ==
-----END SSH SIGNATURE-----";
        assert_eq!(verify_in(ed_sig, &ed_key, "example", &Digests::of(b"testing")), Ok(()));
        assert_eq!(verify_in(ed_sig, &ed_key, "example", &Digests::of(b"tested")), Err(DOESNT_VERIFY));
        let ec_key = b64("AAAAInNrLWVjZHNhLXNoYTItbmlzdHAyNTZAb3BlbnNzaC5jb20AAAAIbmlzdHAyNTYAAABBBNdo6XfhTK080uz5UbGyOcNMo+R3nPXMBxurwH2M1bDtQYbDT6qBE7EdQGkcy/EJDXbzT0KlU9rROjcX+JsgtGAAAAAEc3NoOg==");
        let ec_sig = hex::decode(concat!(
            "00000022736b2d65636473612d736861322d6e69737470323536406f70656e73",
            "73682e636f6d00000049000000201b35a1c6469a43a3d09d490d6ff8ca1bc248",
            "6a2edeb8aa7d119e4c70b9c1811000000021009724a2a4449a90357485ed1df0",
            "161274d20083342b02756794bc3f068fcdc15e01000000ec"
        ))
        .unwrap();
        assert_eq!(check(&ec_key, &ec_sig, b"testing"), Ok(()));
        assert_eq!(check(&ec_key, &ec_sig, b"tested"), Err(DOESNT_VERIFY));
    }
}
