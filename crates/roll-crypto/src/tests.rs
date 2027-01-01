use super::*;
use crate::hmac::Mac as _;
use crate::sha2::Digest as _;

#[test]
fn an_argon2_hash_verifies_and_a_fips_build_rehashes_it_to_pbkdf2() {
    // An argon2id hash as an ordinary build makes them (and roll accounts, IAM users and roll
    // apps stored them before a FIPS build).
    use argon2::password_hash::{PasswordHasher, SaltString};
    let pw = b"correct horse battery staple";
    let argon2id = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, argon2::Params::new(19_456, 2, 1, None).unwrap());
    let old_hash = argon2id.hash_password(pw, &SaltString::encode_b64(&[7u8; 16]).unwrap()).unwrap().to_string();
    let old = password::verify(pw, &old_hash);
    assert!(old.matches);
    assert!(!password::verify(b"correct horse battery stapler", &old_hash).matches);
    assert_eq!(old.rehash, FIPS, "only a FIPS build moves argon2 hashes");
    let new = password::hash(pw).unwrap();
    assert!(new.starts_with(if FIPS { "$pbkdf2-sha256$i=600000,l=32$" } else { "$argon2id$v=19$m=19456,t=2,p=1$" }), "{new}");
    assert!(!new.contains("correct"));
    let again = password::verify(pw, &new);
    assert!(again.matches && !again.rehash);
    assert!(!password::verify(b"x", &new).matches);
    // Either build reads the other's: a FIPS build's hash in an ordinary one, and back.
    let pbkdf2 = "$pbkdf2-sha256$i=1000,l=32$AAECAwQFBgcICQoLDA0ODw$ppsXnjrdPB4KryJ6DrOqKqhkWrhv7PbKAMF1Eml8cZ4";
    let c = password::verify(b"correct horse battery staple", pbkdf2);
    assert!(c.matches, "a PBKDF2 hash verifies in every build");
    assert_eq!(c.rehash, FIPS, "fewer iterations than today's");
}

/// However long the text, and in however many pieces it comes, a hash is the one that another implementation makes, and so is what is
/// sealed: on each processor that has instructions of its own for them, those are what is tested here.
#[test]
fn hashes_and_seals_are_the_same_as_others_make_them() {
    use ::ring::digest;
    let text: Vec<u8> = (0..9_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let key = aead::Aes256Gcm::new(&[7; 32]);
    let other = <aes_gcm::Aes256Gcm as aes_gcm::KeyInit>::new(&[7; 32].into());
    for n in (0..300).chain([511, 512, 513, 4_095, 4_096, 4_097, 9_000]) {
        let t = &text[..n];
        let is = |alg, hash: &[u8]| assert_eq!(digest::digest(alg, t).as_ref(), hash, "{alg:?} of {n} bytes");
        is(&digest::SHA256, &sha2::Sha256::digest(t));
        is(&digest::SHA384, &sha2::Sha384::digest(t));
        is(&digest::SHA512, &sha2::Sha512::digest(t));
        is(&digest::SHA1_FOR_LEGACY_USE_ONLY, &legacy::sha1(legacy::Use::Git, t));
        let (mut a, mut b, mut c) = (sha2::Sha256::new(), sha2::Sha512::new(), legacy::Sha1::new(legacy::Use::Git));
        for piece in t.chunks(1 + n % 97) {
            a.update(piece);
            b.update(piece);
            c.update(piece);
        }
        is(&digest::SHA256, &a.finalize());
        is(&digest::SHA512, &b.finalize());
        is(&digest::SHA1_FOR_LEGACY_USE_ONLY, &c.finalize());
        use aes_gcm::aead::{Aead as _, Payload};
        let (nonce, aad) = ([n as u8; aead::NONCE], &text[..n % 40]);
        let sealed = key.seal_with_nonce(&nonce, aad, t);
        assert_eq!(sealed, other.encrypt(&nonce.into(), Payload { msg: t, aad }).unwrap());
        assert_eq!(key.open_with_nonce(&nonce, aad, &sealed).unwrap().as_slice(), t);
        for at in [0, n, n + aead::TAG - 1] {
            let mut bad = sealed.clone();
            bad[at] ^= 1;
            assert!(key.open_with_nonce(&nonce, aad, &bad).is_none());
        }
        assert!(key.open_with_nonce(&nonce, aad, &sealed[..n.min(aead::TAG - 1)]).is_none());
    }
}

/// What a FIPS build moved runs on the module: the module is in FIPS mode, the types are the
/// module's, and every primitive gives the standards' known answers (so the ordinary build's
/// bytes too).
#[test]
fn the_moved_primitives_are_the_modules_and_give_the_known_answers() {
    require_fips().unwrap();
    if FIPS {
        for name in [std::any::type_name::<sha2::Sha256>(), std::any::type_name::<hmac::Hmac<sha2::Sha256>>()] {
            assert!(name.contains("roll_crypto::sha2::fips") || name.contains("roll_crypto::hmac::fips"), "{name}");
        }
        assert!(std::any::type_name::<ring::hmac::Key>().starts_with("aws_lc_rs::"));
    }
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    // FIPS 180-2's SHA-256 and SHA-512 of "abc".
    assert_eq!(hex(&sha2::Sha256::digest(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    let mut h = sha2::Sha512::new();
    h.update(b"ab");
    h.update(b"c");
    assert!(hex(&h.finalize()).starts_with("ddaf35a193617aba"));
    // RFC 4231 test case 2 (HMAC-SHA256), through `Mac` and the one-shot.
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(b"Jefe").unwrap();
    m.update(b"what do ya want for nothing?");
    let tag = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
    assert_eq!(hex(&m.clone().finalize().into_bytes()), tag);
    assert!(m.verify_slice(&hmac::sha256(b"Jefe", b"what do ya want for nothing?")).is_ok());
    // RFC 5869 test case 1 (HKDF-SHA256).
    let mut okm = [0u8; 42];
    kdf::hkdf_sha256(Some(&(0u8..=12).collect::<Vec<_>>()), &[0x0b; 22], &(0xf0u8..=0xf9).collect::<Vec<_>>(), &mut okm);
    assert_eq!(hex(&okm), "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");
    // RFC 7914 §11's PBKDF2-HMAC-SHA256 ("passwd", "salt", 1 iteration).
    let mut out = [0u8; 16];
    kdf::pbkdf2(kdf::Prf::Sha256, b"passwd", b"salt", 1, &mut out);
    assert_eq!(hex(&out), "55ac046e56e3089fec1691c22544b605");
    // RFC 8032 §7.1 test 1 (Ed25519).
    let seed: [u8; 32] = (0..32).map(|i| u8::from_str_radix(&"9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<_>>().try_into().unwrap();
    let key = ed25519::SigningKey::from_bytes(&seed);
    assert_eq!(hex(&key.public()), "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let sig = key.sign(b"");
    assert!(hex(&sig).starts_with("e5564300c360ac72"));
    assert!(ed25519::verify(&key.public(), b"", &sig));
    // AES-256-GCM: one seals, the other opens, with and without a chosen nonce.
    let k = aead::Aes256Gcm::new(&[7u8; 32]);
    let sealed = k.seal(b"aad", b"value");
    assert_eq!(sealed.len(), aead::NONCE + 5 + aead::TAG);
    assert_eq!(k.open(b"aad", &sealed).unwrap().as_slice(), b"value");
    assert!(k.open(b"other", &sealed).is_none());
    // NIST's GCM test case 13 (a zero key and nonce, no data): the tag only.
    assert_eq!(hex(&aead::Aes256Gcm::new(&[0u8; 32]).seal_with_nonce(&[0u8; 12], b"", b"")), "530f8afbc74536b9a963b4f1c4cb738b");
    // An RSA key the build made signs with it, through ring's API.
    let der = rsa::generate_pkcs8(2048).unwrap();
    let pair = ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap();
    let mut s = vec![0u8; ring::rsa_modulus_len(&pair)];
    pair.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), b"m", &mut s).unwrap();
}

/// MD5 and SHA-1 only through `legacy`, which names every use: nothing else in the crates names
/// them (a dependency, a path, ring's or aws-lc's SHA-1 constants). Tests are out of scope.
#[test]
fn md5_and_sha1_only_through_legacy() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    // The last: MD5's and SHA-1's first state word, which an implementation of either of them has.
    const NAMES: &[&str] = &["md5::", "md_5::", "sha1::", "sha1_11::", "SHA1_FOR_LEGACY", "HMAC_SHA1", "Hmac<Sha1>", "Hmac::<Sha1>", "0x67452301"];
    let mut found = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap().flatten() {
        let dir = entry.path();
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        // pg-engine is a PostgreSQL-compatible server: SQL's `md5()`, `md5` password hashes and
        // pgcrypto's digests are MD5 and SHA-1 by definition. No service of roll's is linked with it
        // (neither rolld nor roll), so no FIPS build holds it.
        if name == "roll-crypto" || name == "pg-engine" || !dir.join("Cargo.toml").exists() {
            continue;
        }
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        for dep in dependencies(&manifest) {
            if ["md-5", "sha1", "sha1_11"].contains(&dep.as_str()) {
                found.push(format!("{name}/Cargo.toml: {dep}"));
            }
        }
        for path in sources(&dir.join("src")) {
            let text = std::fs::read_to_string(&path).unwrap();
            for (n, line) in production(&text).0.lines().enumerate() {
                let bytes = line.as_bytes();
                for pat in NAMES {
                    for (at, _) in line.match_indices(pat) {
                        // A crate's path counts at its start (`legacy::sha1(` is no `sha1::`); a
                        // constant or a type anywhere.
                        let before = at.checked_sub(1).map(|i| bytes[i]);
                        let a_path = pat.ends_with("::");
                        if !(a_path && before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')) && !line.trim_start().starts_with("//") {
                            found.push(format!("{}:{}", path.strip_prefix(crates).unwrap().display(), n + 1));
                        }
                    }
                }
            }
        }
    }
    assert!(found.is_empty(), "MD5 or SHA-1 outside roll_crypto::legacy (name the use there; a FIPS build refuses what protects something): {found:#?}");
}


/// roll search's files (under `crates/search-es/src`) that keep `rand`, and what they draw: nothing
/// there is a credential or names something only its holder may reach. Sampling and scoring draw
/// per row or per document, where a call into the module each time would cost what a userspace
/// generator doesn't. A file that starts making a secret leaves this list.
const SEARCH_NOT_SECRETS: &[(&str, &str)] = &[
    ("meta/names.rs", "index, cluster and node UUIDs, and the id of every document indexed without one"),
    ("search/extra.rs", "random_score's seed when the request gives none"),
    ("xpack/esql/exec.rs", "ES|QL's SAMPLE command, a draw per row"),
    ("xpack/esql/value.rs", "ES|QL's SAMPLE aggregation: reservoirs and their order"),
    ("xpack/ml/dfa.rs", "data frame analytics' randomize_seed when the request gives none"),
    ("xpack/ml/jobs.rs", "a datafeed's default query_delay, random between one and two minutes as Elasticsearch's is"),
    ("xpack/ilm_targets.rs", "the four characters ILM puts in a shrunk or downsampled index's name"),
    ("xpack/inference/services/test.rs", "the YAML suites' test inference services: made-up scores and embeddings"),
    ("opensearch/ism_run.rs", "the job scheduler's jitter"),
    ("opensearch/ppl/func.rs", "PPL's rand()"),
    ("opensearch/srw.rs", "which queries a query set samples"),
    ("engine/source.rs", "a test's documents, from a seeded generator"),
];

/// The packages a manifest depends on outside tests: every `…dependencies` table (a target's too) but
/// `dev-dependencies`, and `[dependencies.<name>]` headers.
fn dependencies(manifest: &str) -> Vec<String> {
    let mut deps = Vec::new();
    let mut inside = false;
    for line in manifest.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']');
            let dev = header.contains("dev-dependencies");
            inside = !dev && header.ends_with("dependencies");
            if let Some((_, dep)) = header.rsplit_once("dependencies.").filter(|_| !dev) {
                deps.push(dep.trim_matches('"').to_string());
            }
        } else if inside && !line.is_empty() && !line.starts_with('#') {
            deps.push(line.split(['=', '.', ' ']).next().unwrap_or_default().trim_matches('"').to_string());
        }
    }
    deps
}

/// Every `.rs` file under `dir`.
fn sources(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut walk = vec![dir.to_path_buf()];
    while let Some(d) = walk.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                walk.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") {
                files.push(path);
            }
        }
    }
    files
}

/// A file's code before its test module (`#[cfg(test)]` on a `mod`), and the module; a
/// `#[cfg(test)]` helper above it still counts as code.
fn production(text: &str) -> (&str, &str) {
    for (at, pat) in text.match_indices("#[cfg(test)]") {
        if text[at + pat.len()..].trim_start().starts_with("mod ") {
            return text.split_at(at);
        }
    }
    (text, "")
}

/// roll secrets' and roll apps' randomness comes from the module in a FIPS build
/// (`roll_crypto::random`): keys, seeds, nonces, passwords and tokens alike, in every crate and
/// file that is roll secrets', roll apps' control plane (its templates' passwords), roll's grant
/// secrets (`rlt_`), roll-access, roll accounts, roll code, roll packages, roll previews, S3,
/// roll Postgres's control plane, roll MCP, Redis, the queue, the CLI, the model gateway's
/// sign-ins and roll search's REST layer (search-es's `src`, but [`SEARCH_NOT_SECRETS`]). What
/// still takes the system's is listed in docs/secrets.md, "A FIPS build".
///
/// Their tests (`tests/` and test modules) take `roll_crypto::random` too: most of these crates
/// don't depend on `getrandom` or `rand`'s `OsRng` any more, so a test naming one breaks the
/// build. Test keys for `rsa` may come from `rand`'s thread RNG (`thread_rng`, `rand::random`):
/// `rsa` wants an `RngCore`, and a test's key protects nothing. A test's generator seeded with a
/// number (`StdRng::seed_from_u64`) takes nothing from the system: its bytes are test data.
#[test]
fn secrets_randomness_through_roll_crypto() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    // Whole crates, their tests too. Not roll-seal: its v1 (X25519) is compiled out of a FIPS build
    // and v2 draws from aws-lc itself. roll secrets'; roll apps, roll-access's grant secrets and
    // device codes, and what the products below make credentials, keys and tokens with
    // (docs/secrets.md, "A FIPS build"); Postgres role passwords and decoy salts, S3's (session
    // tokens, access keys, SSE salts, the API and replication-target keys), roll MCP's hook secrets
    // and bridge bearers, Redis's ACL GENPASS, the queue's password salts and SCRAM nonces, and the
    // CLI's (the fallback file's salt, login's PKCE and state, generated values).
    let whole = [
        "roll-secrets", "roll-secrets-chain", "roll-secrets-wrap", "roll-keyshares",
        "apps-control", "roll-access", "roll-accounts", "code-control", "packages-control", "roll-previews",
        "pg-control", "s3-store", "roll-mcp", "redis-engine", "mq-core", "roll-cli",
    ];
    for c in whole {
        files.extend(sources(&crates.join(c).join("src")).into_iter().map(|f| (f, false)));
        files.extend(sources(&crates.join(c).join("tests")).into_iter().map(|f| (f, true)));
    }
    let single = [
        "rolld/src/secrets.rs", "roll-auth/src/totp.rs", "roll-auth/src/credentials.rs", "roll-auth/src/dpop.rs",
        // The model gateway's subscription sign-ins: OAuth `state` values and PKCE verifiers.
        "model-gateway/src/subscription/oauth.rs",
    ];
    files.extend(sources(&crates.join("rolld/src/secrets")).into_iter().chain(single.map(|f| crates.join(f))).map(|f| (f, false)));
    const ANY: &[&str] = &["getrandom::", "OsRng", "thread_rng", "rand::random", "rand::rng"];
    const IN_TESTS: &[&str] = &["getrandom::", "OsRng", "rand::rng"];
    const SEEDED: &str = "rand::rngs::StdRng::seed_from_u64";
    let mut found = Vec::new();
    // roll search's REST layer: its tokens, API key and service token secrets, signing secrets,
    // password and secret salts, and the ids that are all that names a search someone left open
    // (async search, scroll, point in time). Every file of its `src` but the ones listed as
    // making nothing that protects anything; a line there that no longer applies fails too.
    let search = crates.join("search-es/src");
    files.extend(sources(&search).into_iter().filter(|f| !SEARCH_NOT_SECRETS.iter().any(|(file, _)| *f == search.join(file))).map(|f| (f, false)));
    for (file, _) in SEARCH_NOT_SECRETS {
        let text = std::fs::read_to_string(search.join(file)).unwrap_or_default();
        if !ANY.iter().any(|p| text.contains(p)) {
            found.push(format!("search-es/src/{file}: listed in SEARCH_NOT_SECRETS, but takes no randomness of its own"));
        }
    }
    for (path, test) in files {
        let text = std::fs::read_to_string(&path).unwrap();
        let (code, tests) = if test { ("", text.as_str()) } else { production(&text) };
        let lines = code.lines().map(|l| (l.to_string(), ANY)).chain(tests.lines().map(|l| (l.replace(SEEDED, ""), IN_TESTS)));
        for (n, (line, banned)) in lines.enumerate() {
            if banned.iter().any(|p| line.contains(p)) && !line.trim_start().starts_with("//") {
                found.push(format!("{}:{}", path.strip_prefix(crates).unwrap().display(), n + 1));
            }
        }
    }
    assert!(found.is_empty(), "randomness outside roll_crypto::random where a FIPS build takes it from the module: {found:#?}");
}
