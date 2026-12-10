//! Sealed boxes on the receiving side (crates/roll-seal; docs/secrets.md, "Sealed boxes"): roll
//! secrets backups are sealed to a key only this machine holds.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A fresh key pair: the secret key and the public key, both base64url. P-256
/// (`roll-seal-v2-p256`) with `p256` or in a FIPS build, which has no X25519; X25519 otherwise.
pub fn keypair(p256: bool) -> anyhow::Result<(String, String)> {
    let format = if p256 { roll_seal::Format::P256 } else { roll_seal::Format::default() };
    let k = roll_seal::SecretKey::generate(format).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((URL_SAFE_NO_PAD.encode(k.secret_bytes()), k.public()))
}

/// Open a box (`{v, epk, nonce, ct}`) with the secret key, `context` as the associated data. The
/// box's `v` says which curve the key is on: both are 32 bytes in the key file.
pub fn open(secret_b64: &str, context: &str, sealed: &serde_json::Value) -> anyhow::Result<Vec<u8>> {
    let not_a_box = || anyhow::anyhow!("not a roll-seal-v1 or roll-seal-v2-p256 box");
    let b: roll_seal::Sealed = serde_json::from_value(sealed.clone()).map_err(|_| not_a_box())?;
    let format = b.format().ok_or_else(not_a_box)?;
    let secret: zeroize::Zeroizing<[u8; 32]> = URL_SAFE_NO_PAD
        .decode(secret_b64.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .map(zeroize::Zeroizing::new)
        .ok_or_else(|| anyhow::anyhow!("the key file isn't a backup secret key (roll secrets keygen)"))?;
    let key = roll_seal::SecretKey::from_bytes(format, &secret).map_err(|e| match e {
        roll_seal::Error::Fips => anyhow::anyhow!("{e}"),
        _ => anyhow::anyhow!("this key doesn't open that backup"),
    })?;
    key.open(context, &b).map(|p| p.to_vec()).map_err(|_| anyhow::anyhow!("this key doesn't open that backup"))
}
