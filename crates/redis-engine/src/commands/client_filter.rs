//! The filters of CLIENT LIST and CLIENT KILL (`parseClientFiltersOrReply` and
//! `clientMatchesFilter` in Valkey's networking.c).

use super::client::{Derived, client_type, flags};
use super::{Error, SYNTAX, eq};
use crate::acl::User;
use crate::client::ConnStats;
use crate::clients::View;
use crate::cx::Cx;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The flags of a CLIENT LIST line, as FLAGS filters may name them.
const FLAGS: &[u8] = b"OSMPxbtRBdcuAUreThIiEHN";

/// What a client is compared by, plainly or (`NOT-…`) the other way around.
#[derive(Default)]
struct Terms {
    ids: Option<Vec<u64>>,
    addr: Option<Bytes>,
    laddr: Option<Bytes>,
    ty: Option<u8>,
    user: Option<Arc<User>>,
    flags: Option<Bytes>,
    name: Option<Bytes>,
    lib_name: Option<Bytes>,
    lib_ver: Option<Bytes>,
    db: Option<usize>,
    capa: Option<Bytes>,
    ip: Option<Bytes>,
}

#[derive(Default)]
pub struct ClientFilter {
    is: Terms,
    not: Terms,
    max_age: i64,
    idle: i64,
    pub skip_me: bool,
}

/// `getClientTypeByName`.
fn type_by_name(name: &[u8]) -> Result<u8, Error> {
    Ok(match name.to_ascii_lowercase().as_slice() {
        b"normal" => 0,
        b"slave" | b"replica" => 1,
        b"pubsub" => 2,
        b"master" | b"primary" => 3,
        _ => return Err(Error::msg(format!("ERR Unknown client type '{}'", redis_proto::escape(name)))),
    })
}

fn positive(v: &[u8], what: &str) -> Result<i64, Error> {
    let n = crate::util::parse_i64(v).ok_or_else(|| Error::msg(format!("ERR {what} is not an integer or out of range")))?;
    if n <= 0 {
        return Err(Error::msg(format!("ERR {what} should be greater than 0")));
    }
    Ok(n)
}

impl ClientFilter {
    /// The old `CLIENT KILL <addr>`, which may kill its caller.
    pub fn addr(addr: &Bytes) -> Self {
        Self { is: Terms { addr: Some(addr.clone()), ..Default::default() }, ..Default::default() }
    }

    /// `args`: everything after the subcommand.
    pub fn parse(cx: &Cx, args: &[Bytes], skip_me: bool) -> Result<Self, Error> {
        let mut f = Self { skip_me, ..Default::default() };
        let mut i = 0;
        while i < args.len() {
            let option = args[i].to_ascii_lowercase();
            let (negated, name) = match option.strip_prefix(b"not-") {
                Some(n) => (true, n),
                None => (false, &option[..]),
            };
            let terms = if negated { &mut f.not } else { &mut f.is };
            i += 1;
            if name == b"id" {
                // Every number that follows.
                let ids = terms.ids.get_or_insert_with(Vec::new);
                while let Some(id) = args.get(i).and_then(|a| crate::util::parse_i64(a)) {
                    if id < 1 {
                        return Err(Error::new("ERR client-id should be greater than 0"));
                    }
                    ids.push(id as u64);
                    i += 1;
                }
                continue;
            }
            let v = args.get(i).ok_or(SYNTAX)?;
            i += 1;
            match name {
                b"maxage" if !negated => f.max_age = positive(v, "maxage")?,
                b"idle" if !negated => f.idle = positive(v, "idle")?,
                b"skipme" if !negated => {
                    f.skip_me = if eq(v, "yes") {
                        true
                    } else if eq(v, "no") {
                        false
                    } else {
                        return Err(SYNTAX);
                    }
                }
                b"type" => terms.ty = Some(type_by_name(v)?),
                b"addr" => terms.addr = Some(v.clone()),
                b"laddr" => terms.laddr = Some(v.clone()),
                b"user" => {
                    let u = cx.eng.acl.read().user(v).cloned();
                    terms.user = Some(u.ok_or_else(|| Error::msg(format!("ERR No such user '{}'", redis_proto::escape(v))))?);
                }
                b"flags" | b"capa" => {
                    let known = if name == b"flags" { FLAGS } else { b"r" };
                    if !v.iter().all(|c| known.contains(c)) {
                        let (what, place) = match (name, negated) {
                            (b"flags", false) => ("flags", "provided"),
                            (b"flags", true) => ("flags", "NOT-FLAGS"),
                            (_, false) => ("capa", "provided"),
                            (_, true) => ("capa", "NOT-CAPA"),
                        };
                        return Err(Error::msg(format!("ERR Unknown {what} found in the {place} filter: {}", redis_proto::escape(v))));
                    }
                    *(if name == b"flags" { &mut terms.flags } else { &mut terms.capa }) = Some(v.clone());
                }
                b"name" => terms.name = Some(v.clone()),
                b"lib-name" => terms.lib_name = Some(v.clone()),
                b"lib-ver" => terms.lib_ver = Some(v.clone()),
                b"ip" => terms.ip = Some(v.clone()),
                b"db" => {
                    let (what, count) = (if negated { "NOT-DB" } else { "DB" }, cx.cfg().databases);
                    let n = crate::util::parse_i64(v)
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or_else(|| Error::msg(format!("ERR {what} is not an integer or out of range")))?;
                    if n < 0 || n as usize >= count {
                        return Err(Error::msg(format!("ERR {what} number should be between 0 and {}", count - 1)));
                    }
                    terms.db = Some(n as usize);
                }
                _ => return Err(SYNTAX),
            }
        }
        Ok(f)
    }

    /// Does this client match? `me`: it's the one asking.
    pub fn matches(&self, id: u64, v: &View, d: &Derived, stats: Option<&ConnStats>, me: bool, now: i64) -> bool {
        let idle = || if me { 0 } else { stats.map_or(0, |s| now / 1000 - s.last_interaction.load(Ordering::Relaxed)) };
        let c = Candidate { id, v, d, stats };
        !(self.skip_me && me)
            && (self.max_age == 0 || now / 1000 - v.created_ms / 1000 >= self.max_age)
            && (self.idle == 0 || idle() >= self.idle)
            && self.is.compare(&c).all(|same| same)
            && !self.not.compare(&c).any(|same| same)
    }
}

struct Candidate<'a> {
    id: u64,
    v: &'a View,
    d: &'a Derived<'a>,
    stats: Option<&'a ConnStats>,
}

impl Terms {
    /// Whether the client is what each term given says.
    fn compare(&self, c: &Candidate) -> impl Iterator<Item = bool> {
        let v = c.v;
        let text = |want: &Option<Bytes>, have: Option<&[u8]>| want.as_ref().map(|w| have == Some(&w[..]));
        [
            self.ids.as_ref().map(|ids| ids.contains(&c.id)),
            text(&self.addr, Some(v.addr.as_bytes())),
            text(&self.laddr, Some(v.laddr.as_bytes())),
            self.ty.map(|t| t == client_type(v, c.stats)),
            self.user.as_ref().map(|u| Arc::ptr_eq(u, &v.user)),
            self.flags.as_ref().map(|want| {
                let have = flags(v, c.d, c.stats);
                // A monitor is a replica too.
                want.iter().all(|&f| have.as_bytes().contains(&f) || (f == b'S' && v.monitor))
            }),
            text(&self.name, v.name.as_deref()),
            text(&self.lib_name, v.lib_name.as_deref().map(str::as_bytes)),
            text(&self.lib_ver, v.lib_ver.as_deref().map(str::as_bytes)),
            self.db.map(|db| db == v.db),
            self.capa.as_ref().map(|want| want.is_empty() || v.capa_redirect),
            self.ip.as_ref().map(|ip| from_ip(&v.addr, ip)),
        ]
        .into_iter()
        .flatten()
    }
}

/// `clientMatchesIpFilter`: `ip` is the whole host part of `ip:port` or `[ip]:port`.
fn from_ip(addr: &str, ip: &[u8]) -> bool {
    let addr = addr.as_bytes();
    let Some(rest) = addr.strip_prefix(b"[").unwrap_or(addr).strip_prefix(ip) else { return false };
    let rest = rest.strip_prefix(b"]").unwrap_or(rest);
    rest.first() == Some(&b':') && rest.get(1) != Some(&b'0')
}
