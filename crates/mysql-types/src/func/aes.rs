//! AES_ENCRYPT and AES_DECRYPT. A password longer than the key is folded into it, each byte XORed
//! onto the one before it at that place, as the manual's note on key lengths and everybody who reads
//! such columns outside MySQL have it; with a KDF the key is derived instead.

use super::string::{bytes, int, string, word};
use super::{Call, Def, def};
use crate::cast;
use crate::collation::Collation;
use crate::env::{BlockMode, Env};
use crate::error::{Error, Result};
use crate::value::Value;
use roll_crypto::block::{AesBlocks, BLOCK};
use roll_crypto::kdf::{Prf, hkdf_sha512, pbkdf2};

pub(super) static DEFS: &[Def] = &[
    def("aes_encrypt", 2, 6, |c, e| {
        let n = cast::text_width(c.arg(0)).saturating_mul(c.arg(0).charset().max_len());
        let n = if padded(e) { (n / 16).saturating_add(1).saturating_mul(16) } else { n };
        binary(c, n)
    }, |c, a, e| crypt(c, a, e, true)).nulls(),
    def("aes_decrypt", 2, 6, |c, _| { let n = cast::text_width(c.arg(0)).saturating_mul(c.arg(0).charset().max_len()); binary(c, n) }, |c, a, e| crypt(c, a, e, false)).nulls(),
];

fn binary(c: &mut Call, n: u32) -> Result<()> {
    string(c, n, Collation::BINARY)?;
    c.nullable = true;
    Ok(())
}

fn padded(env: &Env) -> bool {
    matches!(env.block_encryption.mode, BlockMode::Ecb | BlockMode::Cbc)
}

fn crypt(c: &Call, a: &[Value], env: &mut Env, encrypt: bool) -> Result<Value> {
    if a[0].is_null() || a[1].is_null() {
        return Ok(Value::Null);
    }
    let (data, password) = (bytes(c, a, 0, env)?, bytes(c, a, 1, env)?);
    let mode = env.block_encryption;
    let key = AesBlocks::new(&key(c, a, env, &password, mode.key)?).expect("a key of the mode's length");
    let mut iv = [0; BLOCK];
    match (mode.mode, a.len() > 2) {
        // With a KDF its place has to be filled.
        (BlockMode::Ecb, true) if a.len() == 3 => env.warn(1618, "<IV> option ignored"),
        (BlockMode::Ecb, _) => {}
        (_, false) => return Err(Error::new(1582, format!("Incorrect parameter count in the call to native function '{}'", c.def.name))),
        (_, true) => {
            let given = if a[2].is_null() { Default::default() } else { bytes(c, a, 2, env)? };
            let Some(first) = given.first_chunk::<BLOCK>() else {
                return Err(Error::new(1882, format!("The initialization vector supplied to {} is too short. Must be at least {BLOCK} bytes long", c.def.name)));
            };
            iv = *first;
        }
    }
    env.work.build(data.len() + BLOCK)?;
    let given = data;
    let mut data = Vec::with_capacity(given.len() + BLOCK);
    data.extend_from_slice(&given);
    if padded(env) {
        if encrypt {
            let n = BLOCK - data.len() % BLOCK;
            data.resize(data.len() + n, n as u8);
        } else if data.is_empty() || !data.len().is_multiple_of(BLOCK) {
            return Ok(Value::Null);
        }
    }
    match mode.mode {
        BlockMode::Ecb if encrypt => key.encrypt(&mut data),
        BlockMode::Ecb => key.decrypt(&mut data),
        BlockMode::Cbc => for b in data.as_chunks_mut::<BLOCK>().0 {
            if encrypt {
                xor(b, &iv);
                key.encrypt(b);
                iv.copy_from_slice(b);
            } else {
                let before = std::mem::replace(&mut iv, *b);
                key.decrypt(b);
                xor(b, &before);
            }
        },
        BlockMode::Cfb128 | BlockMode::Ofb => for b in data.chunks_mut(BLOCK) {
            key.encrypt(&mut iv);
            let taken: Vec<u8> = b.to_vec();
            xor(b, &iv);
            if mode.mode == BlockMode::Cfb128 {
                // What was sent is what goes on: a last short block needs no next.
                iv[..b.len()].copy_from_slice(if encrypt { b } else { &taken });
            }
        },
        BlockMode::Cfb8 => for b in &mut data {
            env.work.step(4)?;
            let mut stream = iv;
            key.encrypt(&mut stream);
            let taken = *b;
            *b ^= stream[0];
            iv.rotate_left(1);
            iv[BLOCK - 1] = if encrypt { *b } else { taken };
        },
        BlockMode::Cfb1 => for b in &mut data {
            env.work.step(32)?;
            let taken = *b;
            for bit in (0..8).rev() {
                let mut stream = iv;
                key.encrypt(&mut stream);
                *b ^= (stream[0] >> 7) << bit;
                let sent = if encrypt { *b } else { taken } >> bit & 1;
                iv = (u128::from_be_bytes(iv) << 1 | sent as u128).to_be_bytes();
            }
        },
    }
    if padded(env) && !encrypt {
        let n = *data.last().expect("not empty") as usize;
        if !(1..=BLOCK).contains(&n) || data[data.len() - n..].iter().any(|b| *b as usize != n) {
            return Ok(Value::Null);
        }
        data.truncate(data.len() - n);
    }
    Ok(Value::bytes(data))
}

fn xor(b: &mut [u8], with: &[u8]) {
    b.iter_mut().zip(with).for_each(|(a, b)| *a ^= b);
}

fn key(c: &Call, a: &[Value], env: &mut Env, password: &[u8], length: usize) -> Result<Vec<u8>> {
    let mut key = vec![0; length];
    if a.len() < 4 {
        if password.len() > length {
            env.warn(3237, format!("AES key size should be {length} bytes length or secure KDF methods hkdf or pbkdf2_hmac should be used, please provide exact AES key size or use KDF methods for better security."));
        }
        password.chunks(length).for_each(|part| xor(&mut key, part));
        return Ok(key);
    }
    let name = word(c, a, 3, env)?;
    let mut option = |i: usize| -> Result<_> {
        match a.get(i) {
            None => return Ok(Default::default()),
            Some(v) if !v.is_null() => {
                let b = bytes(c, a, i, env)?;
                if b.len() < 256 {
                    return Ok(b);
                }
            }
            Some(_) => {}
        }
        Err(Error::new(3238, "KDF option size is invalid, please provide valid size < 256 bytes and not NULL"))
    };
    if a[3].is_null() {
        option(3)?;
    }
    let salt = option(4)?;
    let info = option(5)?;
    match &name[..] {
        "hkdf" => {
            hkdf_sha512((!salt.is_empty()).then_some(&salt[..]), password, &info, &mut key);
        }
        "pbkdf2_hmac" => {
            let n = if a.len() > 5 { int(c, a, 5, env)? } else { 1000 };
            let n = u32::try_from(n).ok().filter(|n| (1000..=65_535).contains(n))
                .ok_or_else(|| Error::new(3236, "For KDF method pbkdf2_hmac iterations value less than 1000 or more than 65535 is not allowed due to security reasons. Please provide iterations >= 1000 and iterations < 65535"))?;
            // (Each round hashes two blocks of 128 bytes, all in one piece.)
            env.work.before(n as usize * 256)?;
            pbkdf2(Prf::Sha512, password, &salt, n, &mut key);
        }
        _ => return Err(Error::new(3235, "KDF method name is not valid. Please use hkdf or pbkdf2_hmac method name")),
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::AesMode;
    use crate::func::{Arg, resolve};
    use crate::types::Type;

    /// NIST SP 800-38A, appendix F: the first segments of each mode under its 128-bit key.
    #[test]
    fn each_mode_is_the_standards() {
        let bytes = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect::<Vec<_>>();
        let key = bytes("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = bytes("000102030405060708090a0b0c0d0e0f");
        let plain = bytes("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        for (mode, want) in [
            ("ecb", "3ad77bb40d7a3660a89ecaf32466ef97f5d3d58503b9699de785895a96fdbaaf"),
            ("cbc", "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2"),
            ("cfb1", "68b3"),
            ("cfb8", "3b79424c9c0dd436bace9e0ed4586a4f32b9"),
            ("cfb128", "3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b"),
            ("ofb", "3b3fd92eb72dad20333449f8e83cfb4a7789508d16918f03f53c52dac54ed825"),
        ] {
            let mut env = Env { block_encryption: AesMode::parse(&format!("aes-128-{mode}")).unwrap(), ..Env::default() };
            let want = bytes(want);
            let arg = |b: &[u8]| Arg::constant(Value::bytes(b.to_vec()), Type::varchar(b.len() as u32, Collation::BINARY));
            let args = |data: &[u8]| {
                let mut v = vec![data.to_vec(), key.clone()];
                if mode != "ecb" {
                    v.push(iv.clone());
                }
                v
            };
            let mut run = |name: &str, data: &[u8]| {
                let a = args(data);
                let call = resolve(name, a.iter().map(|b| arg(b)).collect(), &env).unwrap();
                call.eval(&a.into_iter().map(Value::bytes).collect::<Vec<_>>(), &mut env).unwrap()
            };
            let made = run("aes_encrypt", &plain);
            let Value::Bytes(b) = &made else { panic!("{made:?}") };
            assert_eq!(b[..want.len()], want, "{mode}");
            assert_eq!(run("aes_decrypt", b), Value::bytes(plain.clone()), "{mode}");
        }
    }
}
