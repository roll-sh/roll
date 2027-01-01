//! For measuring only: MB/s of the hashes, ciphers and checksums roll uses, by length. The best of five turns of 60 ms.
use std::hint::black_box;
use std::time::{Duration, Instant};

const SIZES: [usize; 3] = [64, 4 << 10, 1 << 20];

fn speed(data: &[u8], f: &mut dyn FnMut(&[u8])) -> f64 {
    let (mut n, mut best) = (1u64, 0f64);
    for _ in 0..6 {
        let began = Instant::now();
        let mut did = 0;
        while began.elapsed() < Duration::from_millis(60) {
            for _ in 0..n { f(black_box(data)) }
            did += n;
        }
        best = best.max(did as f64 * data.len() as f64 / began.elapsed().as_secs_f64() / 1e6);
        n = (did / 50).max(1);
    }
    best
}

fn say(what: &str, mut f: impl FnMut(&[u8])) {
    let data: Vec<u8> = (0..1usize << 20).map(|i| (i * 31 % 251) as u8).collect();
    let all = SIZES.map(|n| speed(&data[..n], &mut f));
    println!("{what:34} {:>9.0} {:>9.0} {:>9.0}", all[0], all[1], all[2]);
}

fn main() {
    println!("{:34} {:>9} {:>9} {:>9}   MB/s, {}", "", "64 B", "4 KB", "1 MB", if cfg!(feature = "asm") { "sha2 0.10 with asm" } else { "as it is" });
    say("SHA-256 sha2 0.10", |d| { use sha2::Digest; black_box(sha2::Sha256::digest(d)); });
    say("SHA-512 sha2 0.10", |d| { use sha2::Digest; black_box(sha2::Sha512::digest(d)); });
    if cfg!(feature = "asm") { return }
    say("SHA-256 sha2 0.11", |d| { use sha2_11::Digest; black_box(sha2_11::Sha256::digest(d)); });
    say("SHA-256 ring", |d| { black_box(ring::digest::digest(&ring::digest::SHA256, d)); });
    say("SHA-256 aws-lc", |d| { black_box(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, d)); });
    say("SHA-512 sha2 0.11", |d| { use sha2_11::Digest; black_box(sha2_11::Sha512::digest(d)); });
    say("SHA-512 ring", |d| { black_box(ring::digest::digest(&ring::digest::SHA512, d)); });
    say("SHA-1 sha1 0.10", |d| { use sha1::Digest; black_box(sha1::Sha1::digest(d)); });
    say("SHA-1 sha1 0.11", |d| { use sha1_11::Digest; black_box(sha1_11::Sha1::digest(d)); });
    say("SHA-1 ring", |d| { black_box(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, d)); });
    say("MD5 md-5 0.11", |d| { use md5::Digest; black_box(md5::Md5::digest(d)); });
    {
        use aes_gcm::{AeadInPlace, KeyInit};
        let (k, mut b) = (aes_gcm::Aes256Gcm::new_from_slice(&[7; 32]).unwrap(), Vec::new());
        say("AES-256-GCM aes-gcm 0.10", |d| { b.clear(); b.extend_from_slice(d); black_box(k.encrypt_in_place_detached(&[1; 12].into(), b"", &mut b).unwrap()); });
    }
    {
        use aes_gcm_11::{AeadInOut, KeyInit};
        let (k, mut b) = (aes_gcm_11::Aes256Gcm::new_from_slice(&[7; 32]).unwrap(), Vec::new());
        say("AES-256-GCM aes-gcm 0.11", |d| { b.clear(); b.extend_from_slice(d); black_box(k.encrypt_inout_detached(&[1; 12].into(), b"", b.as_mut_slice().into()).unwrap()); });
    }
    {
        use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
        let (k, mut b) = (LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[7; 32]).unwrap()), Vec::new());
        say("AES-256-GCM ring", |d| { b.clear(); b.extend_from_slice(d); black_box(k.seal_in_place_separate_tag(Nonce::assume_unique_for_key([1; 12]), Aad::empty(), &mut b).unwrap()); });
    }
    say("CRC32C crc32c 0.6", |d| { black_box(crc32c::crc32c(d)); });
    say("CRC32C crc-fast 1.10", |d| { black_box(crc_fast::checksum(crc_fast::CrcAlgorithm::Crc32Iscsi, d)); });
    say("CRC32 crc32fast 1.5", |d| { black_box(crc32fast::hash(d)); });
}
