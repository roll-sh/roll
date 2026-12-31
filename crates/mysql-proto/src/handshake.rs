//! The connection phase: the server's greeting, the client's answer (a request for TLS first, if
//! it wants one), and `COM_CHANGE_USER`, which says the same again later.

use crate::auth::{self, Nonce};
use crate::{Cursor, Malformed, cap, status};

/// The packet a server opens with.
#[derive(Clone, Debug)]
pub struct Greeting<'a> {
    pub version: &'a str,
    pub connection_id: u32,
    pub nonce: &'a Nonce,
    pub capabilities: u32,
    pub charset: u8,
}

impl Greeting<'_> {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(10);
        out.extend_from_slice(self.version.as_bytes());
        out.push(0);
        out.extend_from_slice(&self.connection_id.to_le_bytes());
        out.extend_from_slice(&self.nonce[..8]);
        out.push(0);
        out.extend_from_slice(&(self.capabilities as u16).to_le_bytes());
        out.push(self.charset);
        out.extend_from_slice(&status::AUTOCOMMIT.to_le_bytes());
        out.extend_from_slice(&((self.capabilities >> 16) as u16).to_le_bytes());
        out.push(self.nonce.len() as u8 + 1);
        out.extend_from_slice(&[0; 10]);
        out.extend_from_slice(&self.nonce[8..]);
        out.push(0);
        out.extend_from_slice(auth::CACHING_SHA2.as_bytes());
        out.push(0);
    }
}

/// What a client answers the greeting with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Start TLS, then answer again.
    Tls,
    Login(Login),
    /// A client from before MySQL 4.1, or one that doesn't know authentication plugins.
    TooOld,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    /// What both sides can (the client's flags that the server offered).
    pub capabilities: u32,
    /// The most the client takes in one packet.
    pub max_packet: u32,
    pub charset: u16,
    pub user: String,
    pub auth: Vec<u8>,
    pub database: Option<String>,
    pub plugin: String,
    /// What it says of itself, in its order: at most [`MAX_ATTRIBUTES`] bytes of it.
    pub attributes: Vec<(String, String)>,
    pub zstd_level: u8,
}

/// As much of a client's attributes as MySQL keeps (`performance_schema_session_connect_attrs_size`).
const MAX_ATTRIBUTES: usize = 512;
/// And as many: one may have neither a name nor a value.
const MOST_ATTRIBUTES: usize = 128;
/// More than any name a login can mean something by: a user of 32 characters and a database's id, or a schema of 64, with four bytes
/// each. What is longer is cut to this, and nobody's name. (Whoever logs in is a stranger, and each byte that is no text becomes three.)
const MAX_NAME: usize = 300;

/// Names and values, each with its length. What doesn't fit or isn't well formed is left out: no
/// login fails for it.
fn attributes(bytes: &[u8]) -> Vec<(String, String)> {
    let (mut c, mut out, mut size) = (Cursor(bytes), Vec::new(), 0);
    while let (Ok(name), Ok(value)) = (c.lenenc_bytes(), c.lenenc_bytes()) {
        size += name.len() + value.len();
        if size > MAX_ATTRIBUTES || out.len() == MOST_ATTRIBUTES {
            break;
        }
        out.push((text(name), text(value)));
    }
    out
}

fn text(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

fn cut(s: &[u8]) -> &[u8] {
    &s[..s.len().min(MAX_NAME)]
}

fn some(s: &[u8]) -> Option<String> {
    (!s.is_empty()).then(|| text(cut(s)))
}

impl Answer {
    pub fn decode(payload: &[u8], offered: u32) -> Result<Answer, Malformed> {
        let mut c = Cursor(payload);
        // The old protocol's answer starts with 16 bits of flags, without PROTOCOL_41 among them.
        if payload.len() < 4 || c.u32()? & cap::PROTOCOL_41 == 0 {
            return if payload.len() < 2 { Err(Malformed) } else { Ok(Answer::TooOld) };
        }
        let mut c = Cursor(payload);
        let capabilities = c.u32()? & offered;
        let max_packet = c.u32()?;
        let charset = c.u8()? as u16;
        c.take(23)?;
        if capabilities & cap::SSL != 0 && c.is_empty() {
            return Ok(Answer::Tls);
        }
        if capabilities & cap::PLUGIN_AUTH == 0 {
            return Ok(Answer::TooOld);
        }
        let user = text(cut(c.nul()?));
        let auth = if capabilities & cap::PLUGIN_AUTH_LENENC != 0 {
            c.lenenc_bytes()?
        } else if capabilities & cap::SECURE_CONNECTION != 0 {
            let n = c.u8()?;
            c.take(n as usize)?
        } else {
            c.nul()?
        };
        // (A real one has 32 bytes.)
        let auth = cut(auth).to_vec();
        // From here on clients differ in what they leave off the end.
        let database = if capabilities & cap::CONNECT_WITH_DB != 0 && !c.is_empty() { some(c.nul()?) } else { None };
        let plugin = if c.is_empty() { String::new() } else { text(cut(c.nul().unwrap_or_else(|_| c.rest()))) };
        let attributes = if capabilities & cap::CONNECT_ATTRS != 0 && !c.is_empty() { attributes(c.lenenc_bytes()?) } else { Vec::new() };
        let zstd_level = if capabilities & cap::ZSTD != 0 { c.u8().unwrap_or(3) } else { 0 };
        Ok(Answer::Login(Login { capabilities, max_packet, charset, user, auth, database, plugin, attributes, zstd_level }))
    }
}

/// `COM_CHANGE_USER`: a login on a connection that is open already. What it says of the password
/// was made with the greeting's nonce, so a server asks again with a new one
/// ([`auth::switch`]), and nothing of it is kept here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeUser {
    pub user: String,
    pub database: Option<String>,
    /// Absent: as it was.
    pub charset: Option<u16>,
    pub attributes: Vec<(String, String)>,
}

impl ChangeUser {
    /// The body after the command's byte.
    pub fn decode(body: &[u8], capabilities: u32) -> Result<ChangeUser, Malformed> {
        let mut c = Cursor(body);
        let user = text(cut(c.nul()?));
        let n = c.u8()?;
        c.take(n as usize)?;
        let database = some(c.nul()?);
        let charset = if c.is_empty() { None } else { Some(c.u16()?) };
        let _plugin = c.nul();
        let attributes = if capabilities & cap::CONNECT_ATTRS != 0 { c.lenenc_bytes().map(attributes).unwrap_or_default() } else { Vec::new() };
        Ok(ChangeUser { user, database, charset, attributes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::put_lenenc_bytes;

    fn login(caps: u32, tail: &[u8]) -> Vec<u8> {
        let mut p = caps.to_le_bytes().to_vec();
        p.extend_from_slice(&(1u32 << 24).to_le_bytes());
        p.push(255);
        p.extend_from_slice(&[0; 23]);
        p.extend_from_slice(tail);
        p
    }

    /// The greeting has the very layout MySQL 8.4.13's has.
    #[test]
    fn the_greeting_is_the_real_servers() {
        let real = hex::decode("0a382e342e3133000900000067185b5f671e686a00ffffff0200ffdf15000000000000000000007a4d1f567e412a3a3f6207520063616368696e675f736861325f70617373776f726400").unwrap();
        let mut nonce = [0; 20];
        nonce[..8].copy_from_slice(&real[12..20]);
        nonce[8..].copy_from_slice(&real[39..51]);
        let mut out = Vec::new();
        Greeting { version: "8.4.13", connection_id: 9, nonce: &nonce, capabilities: 0xdfff_ffff, charset: 255 }.encode(&mut out);
        assert_eq!(hex::encode(out), hex::encode(real));
    }

    #[test]
    fn a_login_says_who_and_where_and_how() {
        let caps = cap::PROTOCOL_41 | cap::PLUGIN_AUTH | cap::PLUGIN_AUTH_LENENC | cap::SECURE_CONNECTION | cap::CONNECT_WITH_DB | cap::CONNECT_ATTRS | cap::ZSTD;
        let mut tail = b"app.my-1\0\x03abcshop\0caching_sha2_password\0".to_vec();
        put_lenenc_bytes(&mut tail, b"\x03_os\x05Linux");
        tail.push(9);
        let packet = login(caps, &tail);
        let Ok(Answer::Login(got)) = Answer::decode(&packet, cap::SERVER) else { panic!() };
        assert_eq!((got.user.as_str(), &got.auth[..], got.database.as_deref(), got.plugin.as_str(), got.zstd_level, got.charset), ("app.my-1", &b"abc"[..], Some("shop"), auth::CACHING_SHA2, 9, 255));
        assert_eq!(got.capabilities, caps);
        assert_eq!(got.attributes, [("_os".to_string(), "Linux".to_string())]);
        for cut in 0..packet.len() {
            let _ = Answer::decode(&packet[..cut], cap::SERVER);
        }
        // Capabilities the server didn't offer aren't in force.
        let Ok(Answer::Login(got)) = Answer::decode(&packet, cap::SERVER & !cap::ZSTD) else { panic!() };
        assert_eq!(got.capabilities & cap::ZSTD, 0);
    }

    #[test]
    fn tls_is_asked_for_before_the_login_and_old_clients_are_told() {
        assert_eq!(Answer::decode(&login(cap::PROTOCOL_41 | cap::SSL, b""), cap::SERVER | cap::SSL), Ok(Answer::Tls));
        assert_eq!(Answer::decode(&login(cap::PROTOCOL_41 | cap::SECURE_CONNECTION, b"root\0\0"), cap::SERVER), Ok(Answer::TooOld));
        assert_eq!(Answer::decode(b"\x05\x00\0\0\0root\0", cap::SERVER), Ok(Answer::TooOld));
        assert_eq!(Answer::decode(b"", cap::SERVER), Err(Malformed));
    }

    #[test]
    fn a_change_of_user_may_leave_the_charset_out() {
        let decode = |b: &[u8]| ChangeUser::decode(b, cap::CONNECT_ATTRS);
        let full = decode(b"sh\0\x02xxw\0\xff\0caching_sha2_password\0\x04\x01a\x01b").unwrap();
        assert_eq!(full, ChangeUser { user: "sh".into(), database: Some("w".into()), charset: Some(255), attributes: vec![("a".into(), "b".into())] });
        assert_eq!(decode(b"root\0\0\0").unwrap(), ChangeUser { user: "root".into(), database: None, charset: None, attributes: vec![] });
        assert_eq!(decode(b"root\0"), Err(Malformed));
        assert_eq!(decode(b"root\0\xffab"), Err(Malformed));
    }

    #[test]
    fn attributes_are_kept_up_to_a_size() {
        let mut all = Vec::new();
        for (name, len) in [("a", 100), ("b", 400), ("c", 50)] {
            put_lenenc_bytes(&mut all, name.as_bytes());
            put_lenenc_bytes(&mut all, &vec![b'x'; len]);
        }
        assert_eq!(attributes(&all).iter().map(|(n, v)| (n.as_str(), v.len())).collect::<Vec<_>>(), [("a", 100), ("b", 400)]);
        assert_eq!(attributes(b"\x01a\xfe\xff\xff\xff\xff\xff\xff\xff\xff"), []);
    }
}
