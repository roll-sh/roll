//! The CMS (RFC 5652) shapes SCEP (RFC 8894) needs, and nothing more: a request's pkiMessage (a
//! SignedData around an EnvelopedData) read and checked, and a CertRep written.
//!
//! Reading takes BER, as SCEP clients send it (Windows' writes indefinite lengths and chunked
//! OCTET STRINGs): a bounded reader that only slices its input. No length a peer sent sizes an
//! allocation: a definite length must fit in what's left of the body, an indefinite one runs to
//! its end-of-contents inside it, nesting is at most [`DEPTH_MAX`], and an OCTET STRING put back
//! together from chunks is never longer than the bytes they came in. The body itself is capped
//! by the route (scep.rs). Signed attributes are DER, as CMS asks (their bytes are what's signed).
//!
//! Writing is DER: a CertRep is a SignedData signed by the CA's SCEP RA key, whose content (on
//! SUCCESS) is an EnvelopedData encrypted to the requester's certificate, holding a certs-only
//! SignedData with the issued certificate.

use der::oid::ObjectIdentifier as Oid;
use roll_crypto::envelope;
use roll_crypto::sha2::Digest as _;
use zeroize::Zeroizing;

const DEPTH_MAX: usize = 24;

const DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
const SIGNED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
const ENVELOPED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.3");
const CONTENT_TYPE: Oid = Oid::new_unwrap("1.2.840.113549.1.9.3");
const MESSAGE_DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
const RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");
const SHA256_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.11");
const SHA384_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.12");
const SHA512_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.13");
const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
const SHA384: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.2");
const SHA512: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.3");
const AES128_CBC: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.1.2");
const AES192_CBC: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.1.22");
const AES256_CBC: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.1.42");
// SCEP's attributes (VeriSign's arc, RFC 8894 §3.2.1.2) and failInfoText (§3.2.1.4.5).
const MESSAGE_TYPE: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.2");
const PKI_STATUS: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.3");
const FAIL_INFO: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.4");
const SENDER_NONCE: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.5");
const RECIPIENT_NONCE: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.6");
const TRANSACTION_ID: Oid = Oid::new_unwrap("2.16.840.1.113733.1.9.7");
const FAIL_INFO_TEXT: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.24.1");

/// A transaction id and a nonce are echoed back, so they're bounded.
const TRANSACTION_ID_MAX: usize = 128;
const NONCE_MAX: usize = 64;

// ── reading BER ──

/// One BER element: its tag (low tag numbers only), its content and its whole encoding.
#[derive(Clone, Copy)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub raw: &'a [u8],
    depth: usize,
    definite: bool,
}

pub(crate) type Bad = &'static str;

/// The element at the start of `input`, and what follows it.
fn take(input: &[u8], depth: usize) -> Result<(Tlv<'_>, &[u8]), Bad> {
    const BAD: Bad = "not BER";
    if depth > DEPTH_MAX {
        return Err("nested too deep");
    }
    let (&tag, rest) = input.split_first().ok_or(BAD)?;
    if tag & 0x1f == 0x1f {
        return Err(BAD);
    }
    let (&first, rest) = rest.split_first().ok_or(BAD)?;
    let (len, rest) = match first {
        n if n < 0x80 => (Some(n as usize), rest),
        0x80 => (None, rest),
        n => {
            let k = (n & 0x7f) as usize;
            if k > 4 || rest.len() < k {
                return Err(BAD);
            }
            (Some(rest[..k].iter().fold(0usize, |a, b| a << 8 | *b as usize)), &rest[k..])
        }
    };
    let header = input.len() - rest.len();
    match len {
        Some(n) => {
            if n > rest.len() {
                return Err(BAD);
            }
            Ok((Tlv { tag, content: &rest[..n], raw: &input[..header + n], depth, definite: true }, &rest[n..]))
        }
        // Indefinite: constructed only, its elements up to an end-of-contents, all inside `input`.
        None => {
            if tag & 0x20 == 0 {
                return Err(BAD);
            }
            let mut at = rest;
            loop {
                if at.len() >= 2 && at[0] == 0 && at[1] == 0 {
                    let n = rest.len() - at.len();
                    return Ok((Tlv { tag, content: &rest[..n], raw: &input[..header + n + 2], depth, definite: false }, &at[2..]));
                }
                at = take(at, depth + 1)?.1;
            }
        }
    }
}

/// A whole input that is one element.
pub(crate) fn read(input: &[u8]) -> Result<Tlv<'_>, Bad> {
    match take(input, 0)? {
        (t, []) => Ok(t),
        _ => Err("trailing bytes"),
    }
}

impl<'a> Tlv<'a> {
    /// Its elements, in order.
    pub(crate) fn items(&self) -> Result<Vec<Tlv<'a>>, Bad> {
        if self.tag & 0x20 == 0 {
            return Err("not constructed");
        }
        let mut out = Vec::new();
        let mut rest = self.content;
        while !rest.is_empty() {
            let (t, r) = take(rest, self.depth + 1)?;
            out.push(t);
            rest = r;
        }
        Ok(out)
    }

    fn expect(self, tag: u8, what: &'static str) -> Result<Tlv<'a>, Bad> {
        if self.tag == tag { Ok(self) } else { Err(what) }
    }

    fn is(&self, oid: &Oid) -> bool {
        self.tag == 0x06 && self.content == oid.as_bytes()
    }

    /// An OCTET STRING's bytes (any tag: implicit ones too), put back together if it came in
    /// chunks.
    pub(crate) fn octets(&self) -> Result<std::borrow::Cow<'a, [u8]>, Bad> {
        if self.tag & 0x20 == 0 {
            return Ok(std::borrow::Cow::Borrowed(self.content));
        }
        let mut out = Vec::new();
        for chunk in self.items()? {
            if chunk.tag != 0x04 && chunk.tag != 0x24 {
                return Err("an OCTET STRING's chunk isn't one");
            }
            out.extend_from_slice(&chunk.octets()?);
        }
        Ok(std::borrow::Cow::Owned(out))
    }

    /// A string's text (PrintableString, UTF8String, IA5String).
    fn text(&self) -> Result<String, Bad> {
        if ![0x13, 0x0c, 0x16].contains(&self.tag) {
            return Err("not a string");
        }
        String::from_utf8(self.content.to_vec()).map_err(|_| "not a string")
    }
}

/// The items of `t`, exactly `n` of the first ones required.
fn at_least<'a>(t: &Tlv<'a>, n: usize, what: Bad) -> Result<Vec<Tlv<'a>>, Bad> {
    let items = t.items()?;
    if items.len() < n { Err(what) } else { Ok(items) }
}

// ── writing DER ──

pub(crate) fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let len = n.to_be_bytes();
        let skip = len.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (len.len() - skip) as u8);
        out.extend_from_slice(&len[skip..]);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn oid(o: &Oid) -> Vec<u8> {
    tlv(0x06, o.as_bytes())
}

/// An AlgorithmIdentifier with NULL parameters.
fn alg(o: &Oid) -> Vec<u8> {
    seq(&[&oid(o), &[0x05, 0x00]])
}

fn attribute(o: &Oid, value: &[u8]) -> Vec<u8> {
    seq(&[&oid(o), &tlv(0x31, value)])
}

// ── what the protocol says ──

/// RFC 8894's failInfo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // the RFC's names
pub(crate) enum FailInfo {
    BadAlg = 0,
    BadMessageCheck = 1,
    BadRequest = 2,
    BadCertId = 4,
}

/// Why a request fails: its failInfo and a sentence for `failInfoText` (never a secret).
#[derive(Debug)]
pub(crate) struct Failure {
    pub info: FailInfo,
    pub text: String,
}

impl Failure {
    pub(crate) fn new(info: FailInfo, text: impl Into<String>) -> Failure {
        Failure { info, text: text.into() }
    }
}

/// The hashes a signature may use: no SHA-1 (GetCACaps offers SHA-256 and SHA-512).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn of(alg: &Tlv<'_>) -> Option<Hash> {
        [(SHA256, Hash::Sha256), (SHA384, Hash::Sha384), (SHA512, Hash::Sha512)].into_iter().find(|(o, _)| alg.is(o)).map(|(_, h)| h)
    }

    fn digest(self, b: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => roll_crypto::sha2::Sha256::digest(b).to_vec(),
            Hash::Sha384 => roll_crypto::sha2::Sha384::digest(b).to_vec(),
            Hash::Sha512 => roll_crypto::sha2::Sha512::digest(b).to_vec(),
        }
    }

    fn rsa(self) -> &'static roll_crypto::ring::signature::RsaParameters {
        use roll_crypto::ring::signature as s;
        match self {
            Hash::Sha256 => &s::RSA_PKCS1_2048_8192_SHA256,
            Hash::Sha384 => &s::RSA_PKCS1_2048_8192_SHA384,
            Hash::Sha512 => &s::RSA_PKCS1_2048_8192_SHA512,
        }
    }
}

/// Whether `sig` is an RSA PKCS#1 v1.5 signature over `msg` by the key of `spki` (DER), with
/// `hash` (no other signature SCEP's clients make: their keys decrypt the answer).
pub(crate) fn rsa_verifies(spki: &[u8], hash: Hash, msg: &[u8], sig: &[u8]) -> bool {
    use x509_parser::prelude::FromDer;
    let Ok((_, key)) = x509_parser::x509::SubjectPublicKeyInfo::from_der(spki) else { return false };
    if key.algorithm.algorithm.as_bytes() != RSA.as_bytes() {
        return false;
    }
    roll_crypto::ring::signature::UnparsedPublicKey::new(hash.rsa(), key.subject_public_key.data.as_ref()).verify(msg, sig).is_ok()
}

/// What every CertRep echoes: the request's transaction id and nonce.
pub(crate) struct Echo {
    pub transaction_id: String,
    pub sender_nonce: Vec<u8>,
}

/// The messages roll answers.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    /// PKCSReq (19): an enrolment.
    Enrol,
    /// RenewalReq (17): signed by the certificate it renews.
    Renew,
}

/// A request whose signature checked out.
pub(crate) struct Signed {
    pub kind: Kind,
    /// The signer's certificate (DER): self-signed for an enrolment, the one it renews for a
    /// renewal. Its key signed the request and gets the answer.
    pub signer: Vec<u8>,
    /// The EnvelopedData (a ContentInfo, BER) the CSR is in.
    pub envelope: Vec<u8>,
}

/// A request read: what to echo, and whether it holds up.
pub(crate) struct Request {
    pub echo: Echo,
    pub checked: Result<Signed, Failure>,
}

/// A pkiMessage read: its transaction id and nonce (an error when it hasn't even those: no CertRep
/// can answer it), then its signature, signer and envelope checked.
pub(crate) fn read_request(body: &[u8]) -> Result<Request, Bad> {
    let info = read(body)?.expect(0x30, "not a ContentInfo")?;
    let parts = at_least(&info, 2, "not a ContentInfo")?;
    if !parts[0].is(&SIGNED_DATA) {
        return Err("not a SignedData");
    }
    let signed = parts[1].expect(0xa0, "not a SignedData")?.items()?.into_iter().next().ok_or("not a SignedData")?.expect(0x30, "not a SignedData")?;
    let items = at_least(&signed, 4, "not a SignedData")?;
    // version, digestAlgorithms, encapContentInfo, [certificates], [crls], signerInfos.
    let encap = items[2].expect(0x30, "no encapContentInfo")?;
    let certs = items.iter().find(|t| t.tag == 0xa0).map(Tlv::items).transpose()?.unwrap_or_default();
    let signer_infos = items.last().ok_or("no signerInfos")?.expect(0x31, "no signerInfos")?.items()?;
    let [signer_info] = signer_infos.as_slice() else { return Err("a pkiMessage has one signer") };
    let si = at_least(signer_info, 6, "not a SignerInfo")?;
    // version, sid, digestAlgorithm, [0] signedAttrs, signatureAlgorithm, signature.
    let attrs = si.get(3).filter(|t| t.tag == 0xa0).ok_or("no signed attributes")?;
    let mut found: std::collections::BTreeMap<&[u8], Tlv<'_>> = Default::default();
    for a in attrs.items()? {
        let a = at_least(&a.expect(0x30, "not an attribute")?, 2, "not an attribute")?;
        let values = a[1].expect(0x31, "not an attribute")?.items()?;
        let ([value], 0x06) = (values.as_slice(), a[0].tag) else { return Err("an attribute has one value") };
        if found.insert(a[0].content, *value).is_some() {
            return Err("an attribute twice");
        }
    }
    let get = |o: &Oid| found.get(o.as_bytes()).copied();
    let transaction_id = get(&TRANSACTION_ID).ok_or("no transactionID")?.text()?;
    let sender_nonce = get(&SENDER_NONCE).ok_or("no senderNonce")?.expect(0x04, "senderNonce isn't an OCTET STRING")?.content.to_vec();
    if transaction_id.is_empty() || transaction_id.len() > TRANSACTION_ID_MAX || !transaction_id.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err("a transactionID is 1–128 printable characters");
    }
    if sender_nonce.is_empty() || sender_nonce.len() > NONCE_MAX {
        return Err("a senderNonce is 1–64 bytes");
    }
    let echo = Echo { transaction_id, sender_nonce };
    let checked = check(&encap, &certs, &si, attrs, &get);
    Ok(Request { echo, checked })
}

fn check<'a>(encap: &Tlv<'a>, certs: &[Tlv<'a>], si: &[Tlv<'a>], attrs: &Tlv<'a>, get: &dyn Fn(&Oid) -> Option<Tlv<'a>>) -> Result<Signed, Failure> {
    let bad = |text: &str| Failure::new(FailInfo::BadMessageCheck, text);
    let kind = match get(&MESSAGE_TYPE).and_then(|t| t.text().ok()).as_deref() {
        Some("19") => Kind::Enrol,
        Some("17") => Kind::Renew,
        Some(other) => return Err(Failure::new(FailInfo::BadRequest, format!("roll's SCEP answers PKCSReq (19) and RenewalReq (17), not messageType {other}: every answer is final, so there is nothing to poll"))),
        None => return Err(bad("no messageType")),
    };
    // The content: id-data, an OCTET STRING (maybe in chunks).
    let encap = encap.items().map_err(|_| bad("no encapContentInfo"))?;
    if !encap.first().is_some_and(|t| t.is(&DATA)) {
        return Err(bad("the signed content isn't data"));
    }
    let content = encap.get(1).filter(|t| t.tag == 0xa0).and_then(|t| t.items().ok()).and_then(|i| i.into_iter().next()).ok_or_else(|| bad("the signed content is empty"))?;
    let envelope = content.octets().map_err(|_| bad("the signed content isn't an OCTET STRING"))?.into_owned();
    // The signer, by issuer and serial among the certificates sent.
    let sid = si[1].expect(0x30, "").and_then(|s| at_least(&s, 2, "")).map_err(|_| bad("the signer is named by issuer and serial number only"))?;
    let signer = certs
        .iter()
        .find(|c| x509_parser::parse_x509_certificate(c.raw).is_ok_and(|(_, x)| x.tbs_certificate.issuer.as_raw() == sid[0].raw && x.raw_serial() == sid[1].content))
        .ok_or_else(|| bad("the signer's certificate isn't in the message"))?;
    // The digest, and the signature over the signed attributes (DER, as a SET).
    let digest_alg = si[2].items().ok().and_then(|a| a.first().and_then(Hash::of)).ok_or_else(|| Failure::new(FailInfo::BadAlg, "the digest is SHA-256, SHA-384 or SHA-512"))?;
    if get(&CONTENT_TYPE).is_none_or(|t| !t.is(&DATA)) {
        return Err(bad("the contentType attribute isn't data"));
    }
    let digest = get(&MESSAGE_DIGEST).filter(|t| t.tag == 0x04).ok_or_else(|| bad("no messageDigest"))?;
    if digest.content != digest_alg.digest(&envelope).as_slice() {
        return Err(bad("the messageDigest isn't the content's"));
    }
    if !attrs.definite {
        return Err(bad("signed attributes are DER"));
    }
    let mut signed_attrs = attrs.raw.to_vec();
    signed_attrs[0] = 0x31;
    let sig_alg = si[4].items().ok().and_then(|a| a.into_iter().next()).ok_or_else(|| bad("no signatureAlgorithm"))?;
    let named = [(SHA256_RSA, Hash::Sha256), (SHA384_RSA, Hash::Sha384), (SHA512_RSA, Hash::Sha512)].into_iter().find(|(o, _)| sig_alg.is(o)).map(|(_, h)| h);
    if !(sig_alg.is(&RSA) || named == Some(digest_alg)) {
        return Err(Failure::new(FailInfo::BadAlg, "the signature is RSA PKCS#1 v1.5 with the digest's hash"));
    }
    let signature = si[5].expect(0x04, "").map_err(|_| bad("no signature"))?;
    let (_, cert) = x509_parser::parse_x509_certificate(signer.raw).map_err(|_| bad("the signer's certificate doesn't parse"))?;
    if !rsa_verifies(cert.public_key().raw, digest_alg, &signed_attrs, signature.content) {
        return Err(bad("the signature doesn't verify with the signer's certificate (an RSA key of 2048 bits or more)"));
    }
    Ok(Signed { kind, signer: signer.raw.to_vec(), envelope })
}

/// An RA's certificate (DER) and private key (PKCS#8 DER), to open what was encrypted to it.
pub(crate) struct Ra<'a> {
    pub certificate: &'a [u8],
    pub key: &'a [u8],
}

/// What an envelope held: the content, which RA opened it, and the content key's length (the
/// answer goes back under the same AES).
pub(crate) struct Opened {
    pub content: Zeroizing<Vec<u8>>,
    pub ra: usize,
    pub key_len: usize,
}

fn issuer_and_serial(cert: &[u8]) -> Option<Vec<u8>> {
    let (_, x) = x509_parser::parse_x509_certificate(cert).ok()?;
    Some(seq(&[x.tbs_certificate.issuer.as_raw(), &tlv(0x02, x.raw_serial())]))
}

/// The EnvelopedData of a request opened with the RA it was encrypted to: RSA key transport
/// (PKCS#1 v1.5) and AES-CBC. Every way it can fail past finding the RA says the same thing: a
/// wrong key from [`envelope::unwrap_key`] is random, so the AES's padding or the content then
/// fails as a bad padding would, and nothing tells them apart.
pub(crate) fn open(envelope: &[u8], ras: &[Ra<'_>]) -> Result<Opened, Failure> {
    let bad = |text: &str| Failure::new(FailInfo::BadMessageCheck, text);
    let info = read(envelope).and_then(|t| t.expect(0x30, "")).and_then(|t| at_least(&t, 2, "")).map_err(|_| bad("the content isn't an EnvelopedData"))?;
    if !info[0].is(&ENVELOPED_DATA) {
        return Err(bad("the content isn't an EnvelopedData"));
    }
    let env = info[1].expect(0xa0, "").ok().and_then(|t| t.items().ok()).and_then(|i| i.into_iter().next()).and_then(|t| t.expect(0x30, "").ok()).ok_or_else(|| bad("the content isn't an EnvelopedData"))?;
    // version, [0] originatorInfo, recipientInfos, encryptedContentInfo, [1] unprotectedAttrs.
    let items: Vec<Tlv<'_>> = env.items().map_err(|_| bad("the EnvelopedData doesn't parse"))?.into_iter().filter(|t| t.tag != 0xa0 && t.tag != 0xa1).collect();
    let (Some(recipients), Some(content_info)) = (items.get(1), items.get(2)) else { return Err(bad("the EnvelopedData doesn't parse")) };
    let ours: Vec<Option<Vec<u8>>> = ras.iter().map(|r| issuer_and_serial(r.certificate)).collect();
    // A KeyTransRecipientInfo (a SEQUENCE: version, rid, keyEncryptionAlgorithm, encryptedKey) to
    // one of the RAs.
    let mut found = None;
    for r in recipients.expect(0x31, "").and_then(|t| t.items()).map_err(|_| bad("no recipientInfos"))? {
        let Ok(r) = r.expect(0x30, "").and_then(|t| at_least(&t, 4, "")) else { continue };
        if let Some(i) = ours.iter().position(|o| o.as_deref() == Some(r[1].raw)) {
            found = Some((i, r));
            break;
        }
    }
    let (ra, r) = found.ok_or_else(|| Failure::new(FailInfo::BadCertId, "the request isn't encrypted to this CA's SCEP certificate: fetch GetCACert again"))?;
    if !r[2].items().ok().and_then(|a| a.into_iter().next()).is_some_and(|o| o.is(&RSA)) {
        return Err(Failure::new(FailInfo::BadAlg, "the content key is wrapped with RSA PKCS#1 v1.5 (rsaEncryption)"));
    }
    let wrapped = r[3].expect(0x04, "").map_err(|_| bad("no encryptedKey"))?;
    // encryptedContentInfo: contentType, contentEncryptionAlgorithm { AES-CBC, IV }, [0] content.
    let eci = content_info.expect(0x30, "").and_then(|t| at_least(&t, 3, "")).map_err(|_| bad("no encrypted content"))?;
    let cea = eci[1].expect(0x30, "").and_then(|t| at_least(&t, 2, "")).map_err(|_| bad("no content encryption algorithm"))?;
    let key_len = [(AES128_CBC, 16), (AES192_CBC, 24), (AES256_CBC, 32)].into_iter().find(|(o, _)| cea[0].is(o)).map(|(_, n)| n).ok_or_else(|| Failure::new(FailInfo::BadAlg, "the content is encrypted with AES-CBC (128, 192 or 256): GetCACaps says AES"))?;
    let iv: [u8; 16] = cea[1].expect(0x04, "").ok().and_then(|t| t.content.try_into().ok()).ok_or_else(|| bad("an AES-CBC IV is 16 bytes"))?;
    if eci[2].tag & 0x1f != 0 || eci[2].tag & 0xc0 != 0x80 {
        return Err(bad("no encrypted content"));
    }
    let ciphertext = eci[2].octets().map_err(|_| bad("no encrypted content"))?;
    let key = envelope::unwrap_key(ras[ra].key, wrapped.content, key_len).ok_or_else(|| Failure::new(FailInfo::BadMessageCheck, "this CA's SCEP key doesn't open"))?;
    let content = envelope::aes_cbc_decrypt(&key, &iv, &ciphertext).ok_or_else(|| bad("the request doesn't decrypt to a CSR"))?;
    Ok(Opened { content, ra, key_len })
}

/// What a CertRep says.
pub(crate) enum Status {
    /// The issued certificate (DER), encrypted to the requester (its certificate, DER) under AES
    /// with a key of `key_len` bytes.
    Success { issued: Vec<u8>, to: Vec<u8>, key_len: usize },
    Failure(Failure),
}

/// A CertRep (DER), signed by the RA (its certificate and PKCS#8 key, DER).
pub(crate) fn cert_rep(echo: &Echo, status: &Status, ra_cert: &[u8], ra_key: &[u8]) -> Result<Vec<u8>, String> {
    let content = match status {
        Status::Success { issued, to, key_len } => envelope_to(&crate::est::certs_only(std::slice::from_ref(issued)), to, *key_len)?,
        Status::Failure(_) => Vec::new(),
    };
    let nonce: [u8; 16] = roll_crypto::random_array();
    let mut attrs = vec![
        attribute(&CONTENT_TYPE, &oid(&DATA)),
        attribute(&MESSAGE_DIGEST, &tlv(0x04, &Hash::Sha256.digest(&content))),
        attribute(&MESSAGE_TYPE, &tlv(0x13, b"3")),
        attribute(&TRANSACTION_ID, &tlv(0x13, echo.transaction_id.as_bytes())),
        attribute(&SENDER_NONCE, &tlv(0x04, &nonce)),
        attribute(&RECIPIENT_NONCE, &tlv(0x04, &echo.sender_nonce)),
    ];
    match status {
        Status::Success { .. } => attrs.push(attribute(&PKI_STATUS, &tlv(0x13, b"0"))),
        Status::Failure(f) => {
            attrs.push(attribute(&PKI_STATUS, &tlv(0x13, b"2")));
            attrs.push(attribute(&FAIL_INFO, &tlv(0x13, (f.info as u8).to_string().as_bytes())));
            attrs.push(attribute(&FAIL_INFO_TEXT, &tlv(0x0c, f.text.as_bytes())));
        }
    }
    // DER's SET OF order.
    attrs.sort();
    let attrs = attrs.concat();
    let signature = {
        use roll_crypto::ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
        let pair = RsaKeyPair::from_pkcs8(ra_key).map_err(|_| "the SCEP RA's key doesn't open".to_string())?;
        let mut sig = vec![0u8; roll_crypto::ring::rsa_modulus_len(&pair)];
        pair.sign(&RSA_PKCS1_SHA256, &roll_crypto::ring::rand::SystemRandom::new(), &tlv(0x31, &attrs), &mut sig).map_err(|_| "signing a CertRep".to_string())?;
        sig
    };
    let sid = issuer_and_serial(ra_cert).ok_or("the SCEP RA's certificate doesn't parse")?;
    let signer_info = seq(&[&[0x02, 0x01, 0x01], &sid, &alg(&SHA256), &tlv(0xa0, &attrs), &alg(&RSA), &tlv(0x04, &signature)]);
    let encap = seq(&[&oid(&DATA), &tlv(0xa0, &tlv(0x04, &content))]);
    let signed = seq(&[&[0x02, 0x01, 0x01], &tlv(0x31, &alg(&SHA256)), &encap, &tlv(0xa0, ra_cert), &tlv(0x31, &signer_info)]);
    Ok(seq(&[&oid(&SIGNED_DATA), &tlv(0xa0, &signed)]))
}

/// `content` in an EnvelopedData (a ContentInfo) for the key of `to` (a certificate, DER): a fresh
/// AES-CBC key of `key_len` bytes, wrapped with RSA PKCS#1 v1.5.
fn envelope_to(content: &[u8], to: &[u8], key_len: usize) -> Result<Vec<u8>, String> {
    let (_, cert) = x509_parser::parse_x509_certificate(to).map_err(|_| "the requester's certificate doesn't parse".to_string())?;
    let mut key = Zeroizing::new(vec![0u8; key_len]);
    roll_crypto::random(&mut key);
    let wrapped = envelope::wrap_key(cert.public_key().raw, &key)?;
    let (iv, ciphertext) = envelope::aes_cbc_encrypt(&key, content).ok_or("an AES key's length")?;
    let cbc = match key_len {
        16 => AES128_CBC,
        24 => AES192_CBC,
        _ => AES256_CBC,
    };
    let rid = issuer_and_serial(to).ok_or("the requester's certificate doesn't parse")?;
    let recipient = seq(&[&[0x02, 0x01, 0x00], &rid, &alg(&RSA), &tlv(0x04, &wrapped)]);
    let eci = seq(&[&oid(&DATA), &seq(&[&oid(&cbc), &tlv(0x04, &iv)]), &tlv(0x80, &ciphertext)]);
    let env = seq(&[&[0x02, 0x01, 0x00], &tlv(0x31, &recipient), &eci]);
    Ok(seq(&[&oid(&ENVELOPED_DATA), &tlv(0xa0, &env)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ber_is_read_within_its_bounds() {
        // A length past the end, a length of five bytes, an indefinite primitive, a missing
        // end-of-contents: refused, never read past the input.
        for bad in [&[0x30, 0x05, 0x02, 0x01][..], &[0x30, 0x85, 0, 0, 0, 0, 1, 0], &[0x04, 0x80, 0, 0], &[0x30, 0x80, 0x02, 0x01, 0x00]] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
        // Nesting past the cap is refused, however short.
        let deep: Vec<u8> = std::iter::repeat_n([0x30u8, 0x80], DEPTH_MAX + 2).flatten().chain(std::iter::repeat_n(0u8, 2 * (DEPTH_MAX + 2))).collect();
        assert!(read(&deep).is_err());
        // An indefinite OCTET STRING in chunks is put back together.
        let chunked = [0x24, 0x80, 0x04, 0x02, b'a', b'b', 0x04, 0x01, b'c', 0x00, 0x00];
        assert_eq!(&*read(&chunked).unwrap().octets().unwrap(), b"abc");
    }

    #[test]
    fn oids_encode_as_the_rfcs_write_them() {
        assert_eq!(oid(&MESSAGE_TYPE), [0x06, 0x0a, 0x60, 0x86, 0x48, 0x01, 0x86, 0xf8, 0x45, 0x01, 0x09, 0x02]);
        assert_eq!(oid(&SIGNED_DATA), [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02]);
    }
}
