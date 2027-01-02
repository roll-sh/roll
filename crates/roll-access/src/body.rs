//! What the gate reads of a request's body: of its bytes and of what they become in memory no more at a time than a node has
//! room for, and an account its part of that. Of its fields only those that a route can be decided by are read whole ([`READ`]).

use crate::catalog::Row;
use axum::body::Body;
use axum::http::StatusCode;
use budget::Who;
use budget::room::{NoRoom, Place, Product, Room, arrives_by};
use bytes::Bytes;
use http_body_util::BodyExt;
use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::time::Instant;

/// The longest body the gate reads. (Twice as much is kept of an account's room for bytes, so what they become can have the rest.)
pub(crate) const MOST: usize = 4 << 20;
/// So long one waits for room.
const WAITS: Duration = Duration::from_secs(5);
/// What one account may have of the node's [`Room`] here: about, as what a body becomes is counted, not measured.
const ACCOUNT: usize = 64 << 20;
/// The most that one body may become.
const BECOMES: usize = ACCOUNT - 2 * MOST;
/// The same of one that a person is asked about, and of a message: there is room beside it for what the gate decodes of the same
/// request, or of the call that it leads to.
const ASKED: usize = 24 << 20;

/// The fields of a body (at its top, or of the objects it lists) that a route can be decided by, however long they are. Any other
/// is read if it's [`SHORT`]; of a longer one the gate sees that it's there, and of which kind it is. That's enough where only that
/// is asked: a fetch's `git`, [`crate::flow::OWN_DEPLOY_FIELDS`], `roll_auth::mcp::PUBLIC_BOT_FIELDS`.
pub(crate) const READ: &[&str] = &[
    "access", "Action", "approvals", "arguments", "bucket", "buckets", "build", "bypass", "closed_by", "cloudflare_token",
    "cluster", "command", "configs", "copy_from", "cql", "data", "destination", "digitalocean_token", "environment", "freeze",
    "from", "function", "guardrail", "id", "key", "keyspace", "kind", "links", "maintenance", "masking", "method", "name",
    "notifications", "org", "owner", "pages", "parent", "path", "permission", "policy", "preset", "project", "protected",
    "provider", "public", "public_access_block", "publish", "query", "queue", "read_only", "ref", "replace", "replication",
    "repo", "rotate", "run", "secret", "settings", "snippets", "source", "sql", "statement", "statements", "steps", "subject",
    "to", "topic", "user", "variables_from", "visibility", "website",
];
pub(crate) const SHORT: usize = 4 << 10;
/// Of the objects such a field lists only these fields decide anything: beside a statement stand its values.
const LISTED: &[(&str, &[&str])] = &[("statements", &["sql"])];

/// Why a body wasn't read.
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// Its bytes, or what they become.
    TooLarge,
    /// As much is being read already.
    Busy,
    Late,
    Broken,
    /// It isn't what the route reads.
    Bad(String),
}

impl From<NoRoom> for Unread {
    fn from(no: NoRoom) -> Unread {
        if no == NoRoom::TooLarge { Unread::TooLarge } else { Unread::Busy }
    }
}

impl Unread {
    pub fn says(self) -> (StatusCode, &'static str, String) {
        match self {
            Unread::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("the body is over {} MiB, or has too many values for its length", MOST >> 20)),
            Unread::Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy", "as much as roll reads at a time is being read already; try again in a moment".into()),
            Unread::Late => (StatusCode::REQUEST_TIMEOUT, "timeout", "the body took too long to arrive".into()),
            Unread::Broken => (StatusCode::BAD_REQUEST, "bad_request", "the body didn't arrive whole".into()),
            Unread::Bad(why) => (StatusCode::BAD_REQUEST, "bad_request", why),
        }
    }
}

/// Bytes that are counted until nobody has them any more, the route included.
struct Counted {
    bytes: Vec<u8>,
    _place: Place,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// A body as the gate decoded it, counted while anybody has it.
pub struct Json {
    value: Value,
    place: Place,
}

impl Deref for Json {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.value
    }
}

pub(crate) fn decoded(json: &Option<Arc<Json>>) -> Option<&Value> {
    json.as_ref().map(|j| &j.value)
}

/// Whose the bodies of a request are ([`Bodies`]), on one that the gate let through, for who decodes one after it.
#[derive(Clone)]
pub struct Whose(pub(crate) Who);

impl Whose {
    /// As the gate said; an admin's session, which it lets through by itself, is that person's; else the operator's.
    pub fn of(ext: &axum::http::Extensions) -> Who {
        let admin = || ext.get::<roll_auth::SignedIn>().map(|p| Who::new(&p.user, &p.user));
        ext.get::<Whose>().map(|w| w.0.clone()).or_else(admin).unwrap_or_else(operator)
    }
}

/// Who calls with the operator's own credential.
pub(crate) fn operator() -> Who {
    Who::new("operator", "operator")
}

/// What is being read, of everybody.
pub struct Bodies {
    everybodys: Arc<Product>,
    /// The operator's own, in a room of its own: nobody else can fill it.
    operators: Arc<Product>,
    too_large: AtomicU64,
    busy: AtomicU64,
}

/// How many bodies a node refused since it began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refusals {
    /// They were too long, or would have become too much.
    pub too_large: u64,
    /// There was no room for them: their account's, or the node's.
    pub busy: u64,
}

impl Default for Bodies {
    /// In a room that nothing else takes from.
    fn default() -> Self {
        Bodies::of(&Room::new(0))
    }
}

impl Bodies {
    /// What is read of bodies is taken from `room`.
    pub fn of(room: &Arc<Room>) -> Self {
        let part = |room: &Arc<Room>, name| room.product(name, ACCOUNT, ACCOUNT);
        Bodies { everybodys: part(room, "gate"), operators: part(&Room::new(0), "operator"), too_large: AtomicU64::new(0), busy: AtomicU64::new(0) }
    }

    /// All of a JSON body of up to `most` bytes that nobody has read yet, for a server that takes it apart itself. It counts as what
    /// the gate reads does, for whose request it is (`ext`).
    pub async fn message(&self, ext: &axum::http::Extensions, body: Body, most: usize) -> Result<(Value, Place), Unread> {
        let who = Whose::of(ext);
        let bytes = self.bytes(&who, body, most).await?;
        let json = self.counted(self.decoded(&who, &bytes, None, ASKED).await)?;
        Ok((json.value, json.place))
    }

    fn room(&self, who: &Who) -> &Arc<Product> {
        if *who == operator() { &self.operators } else { &self.everybodys }
    }

    /// How much all bodies take that are being read or kept now, about.
    pub fn held(&self) -> usize {
        self.everybodys.held() + self.operators.held()
    }

    pub fn refusals(&self) -> Refusals {
        Refusals { too_large: self.too_large.load(Relaxed), busy: self.busy.load(Relaxed) }
    }

    fn counted<T>(&self, read: Result<T, Unread>) -> Result<T, Unread> {
        match &read {
            Err(Unread::TooLarge) => _ = self.too_large.fetch_add(1, Relaxed),
            Err(Unread::Busy) => _ = self.busy.fetch_add(1, Relaxed),
            _ => {}
        }
        read
    }

    /// `body`'s bytes, all of them, if they're no more than `most`.
    pub(crate) async fn bytes(&self, who: &Who, body: Body, most: usize) -> Result<Bytes, Unread> {
        let arrived = self.arrived(who, body, most).await;
        // (One that was only to be read if it's short was refused for something else.)
        if most < MOST { arrived } else { self.counted(arrived) }
    }

    async fn arrived(&self, who: &Who, mut body: Body, most: usize) -> Result<Bytes, Unread> {
        let (room, began) = (self.room(who), Instant::now());
        let (mut place, mut read) = (None::<Place>, Vec::new());
        loop {
            let frame = tokio::select! {
                () = async { match &place { Some(place) => place.told().await, None => std::future::pending().await } } => return Err(Unread::Busy),
                frame = tokio::time::timeout_at(arrives_by(began, read.len()), body.frame()) => frame,
            };
            let frame = match frame {
                Err(_) => return Err(Unread::Late),
                Ok(None) => break,
                Ok(Some(Err(_))) => return Err(Unread::Broken),
                Ok(Some(Ok(frame))) => frame,
            };
            let Ok(data) = frame.into_data() else { continue };
            let all = read.len() + data.len();
            if all > most {
                return Err(Unread::TooLarge);
            }
            // (By what has arrived: who only says that much is coming takes nobody's room.)
            if all > read.capacity() {
                let size = all.max(2 * read.capacity()).clamp(SHORT, most.max(SHORT));
                let until = Instant::now() + WAITS;
                match &mut place {
                    Some(place) => room.more(place, size - place.size(), until).await?,
                    none => *none = Some(room.arriving(who, size, until).await?),
                }
                read.reserve_exact(size - read.len());
            }
            read.extend_from_slice(&data);
            place.iter().for_each(|place| place.read(read.len()));
        }
        let Some(place) = place else { return Ok(Bytes::new()) };
        read.shrink_to_fit();
        // It's no longer among those that arrive: the route has it, for as long as it likes.
        let _place = place.arrived(room, read.capacity(), Instant::now() + WAITS).await?;
        Ok(Bytes::from_owner(Counted { bytes: read, _place }))
    }

    /// The JSON that `row` is decided by, `None` for an empty body and for one the row reads as bytes: the one way the gate decodes
    /// a body. One it can't read is an error, never an empty body.
    pub(crate) async fn json(&self, who: &Who, row: &Row, bytes: &[u8]) -> Result<Option<Arc<Json>>, Unread> {
        if !row.reads_json() || bytes.trim_ascii().is_empty() {
            return Ok(None);
        }
        let json = self.counted(self.decoded(who, bytes, Some(SHORT), BECOMES).await)?;
        row.check_body(Some(&json)).map_err(Unread::Bad)?;
        Ok(Some(Arc::new(json)))
    }

    /// All of a JSON body, for a person who is asked about it. `read`: what the gate has of it, which is never more.
    pub(crate) async fn asked(&self, who: &Who, bytes: &[u8], read: Option<&Json>) -> Result<Json, Unread> {
        if read.is_some_and(|r| r.place.size() > ASKED) {
            return self.counted(Err(Unread::TooLarge));
        }
        self.counted(self.decoded(who, bytes, None, ASKED).await)
    }

    async fn decoded(&self, who: &Who, bytes: &[u8], short: Option<usize>, most: usize) -> Result<Json, Unread> {
        // Most of a body is text and becomes about as long. One that becomes more is begun again with more room.
        let (mut room, until) = (2 * bytes.len() + SHORT, Instant::now() + WAITS);
        loop {
            let mut place = self.room(who).wait(who, room, until).await?;
            match decode(bytes, room, short) {
                Ok((value, takes)) => {
                    place.shrink_to(takes);
                    return Ok(Json { value, place });
                }
                Err(Refused::NotJson) => return Err(Unread::Bad("the body isn't JSON roll can read".into())),
                Err(Refused::Room) if room >= most => return Err(Unread::TooLarge),
                Err(Refused::Room) => room = (4 * room).min(most),
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Refused {
    NotJson,
    /// It takes more than it may.
    Room,
}

/// `bytes` as JSON, and about how much memory that takes, at most `room`. `short`: a body's fields other than [`READ`] up to that
/// length; without it all of it.
fn decode(bytes: &[u8], room: usize, short: Option<usize>) -> Result<(Value, usize), Refused> {
    let mut left = Left { room, all: room, short: short.unwrap_or(0) };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let read = match short.is_some() {
        true => Top { left: &mut left, listed: false }.deserialize(&mut de),
        false => Whole(&mut left).deserialize(&mut de),
    };
    match read.and_then(|v| de.end().map(|()| v)) {
        Ok(v) => Ok((v, left.all - left.room)),
        Err(_) if left.room == 0 => Err(Refused::Room),
        Err(_) => Err(Refused::NotJson),
    }
}

/// How much memory a value may still take.
struct Left {
    /// 0: it asked for more than there was.
    room: usize,
    all: usize,
    short: usize,
}

/// What the allocator adds to a piece, about.
const PIECE: usize = 16;
const VALUE: usize = size_of::<Value>();
/// An object keeps its fields in nodes of eleven.
const NODE: usize = 11 * (size_of::<String>() + VALUE) + PIECE;

impl Left {
    fn take<E: serde::de::Error>(&mut self, n: usize) -> Result<(), E> {
        self.room = self.room.saturating_sub(n);
        if self.room == 0 { Err(E::custom("it takes too much memory")) } else { Ok(()) }
    }

    /// One more in a list that has `len`, whose room doubles.
    fn item<E: serde::de::Error>(&mut self, len: usize) -> Result<(), E> {
        match len {
            0 => self.take(4 * VALUE + PIECE),
            n if n >= 4 && n.is_power_of_two() => self.take(n * VALUE),
            _ => Ok(()),
        }
    }

    /// One more field in an object that has `len`: a node is at least half full.
    fn field<E: serde::de::Error>(&mut self, len: usize, name: &str) -> Result<(), E> {
        self.take(name.len() + PIECE + if len.is_multiple_of(5) { NODE } else { 0 })
    }
}

/// Any value, all of it.
struct Whole<'a>(&'a mut Left);

impl<'de> DeserializeSeed<'de> for Whole<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Whole<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
        self.0.take(v.len() + PIECE)?;
        Ok(v.into())
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut s: S) -> Result<Value, S::Error> {
        let mut out = Vec::new();
        while let Some(v) = s.next_element_seed(Whole(&mut *self.0))? {
            self.0.item(out.len())?;
            out.push(v);
        }
        Ok(out.into())
    }
    fn visit_map<M: MapAccess<'de>>(self, mut m: M) -> Result<Value, M::Error> {
        let mut out = Map::new();
        while let Some(k) = m.next_key::<String>()? {
            self.0.field(out.len(), &k)?;
            let v = m.next_value_seed(Whole(&mut *self.0))?;
            out.insert(k, v);
        }
        Ok(out.into())
    }
}

/// A body: the fields of [`READ`] whole, and short ones. Of a list of objects (`listed`: in it) each is read so.
struct Top<'a> {
    left: &'a mut Left,
    listed: bool,
}

impl<'de> DeserializeSeed<'de> for Top<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Top<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
        Whole(self.left).visit_str(v)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut s: S) -> Result<Value, S::Error> {
        if self.listed {
            return Whole(self.left).visit_seq(s);
        }
        let mut out = Vec::new();
        while let Some(v) = s.next_element_seed(Top { left: &mut *self.left, listed: true })? {
            self.left.item(out.len())?;
            out.push(v);
        }
        Ok(out.into())
    }
    fn visit_map<M: MapAccess<'de>>(self, mut m: M) -> Result<Value, M::Error> {
        let mut out = Map::new();
        while let Some(k) = m.next_key::<String>()? {
            let text = m.next_value::<&'de RawValue>()?;
            self.left.field(out.len(), &k)?;
            let v = field(&k, text.get(), self.left).map_err(M::Error::custom)?;
            out.insert(k, v);
        }
        Ok(out.into())
    }
}

/// Field `name` of a body, whose value is `text`.
fn field(name: &str, text: &str, left: &mut Left) -> serde_json::Result<Value> {
    let mut de = serde_json::Deserializer::from_str(text);
    if let Some((_, only)) = LISTED.iter().find(|(f, _)| *f == name && text.starts_with('[')) {
        return Listed { only, left }.deserialize(&mut de);
    }
    if READ.contains(&name) || text.len() <= left.short {
        return Whole(left).deserialize(&mut de);
    }
    Ok(match text.as_bytes()[0] {
        b'{' => Value::Object(Map::new()),
        b'[' => Value::Array(Vec::new()),
        b'"' => Value::String(String::new()),
        _ => Whole(left).deserialize(&mut de)?,
    })
}

/// A list of objects, and of each the fields `only`; anything else in it as it is.
struct Listed<'a> {
    only: &'a [&'a str],
    left: &'a mut Left,
}

impl<'de> DeserializeSeed<'de> for Listed<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Listed<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut s: S) -> Result<Value, S::Error> {
        let mut out = Vec::new();
        while let Some(text) = s.next_element::<&'de RawValue>()? {
            let mut de = serde_json::Deserializer::from_str(text.get());
            let v = match text.get().as_bytes()[0] {
                b'{' => Only { only: self.only, left: &mut *self.left }.deserialize(&mut de),
                _ => Whole(&mut *self.left).deserialize(&mut de),
            };
            self.left.item(out.len())?;
            out.push(v.map_err(S::Error::custom)?);
        }
        Ok(out.into())
    }
}

struct Only<'a> {
    only: &'a [&'a str],
    left: &'a mut Left,
}

impl<'de> DeserializeSeed<'de> for Only<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Only<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut m: M) -> Result<Value, M::Error> {
        let mut out = Map::new();
        while let Some(k) = m.next_key::<String>()? {
            if self.only.contains(&&*k) {
                self.left.field(out.len(), &k)?;
                let v = m.next_value_seed(Whole(&mut *self.left))?;
                out.insert(k, v);
            } else {
                m.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(out.into())
    }
}

#[cfg(test)]
impl Row {
    /// [`Bodies::json`] where there is room.
    pub(crate) fn body(&self, bytes: &[u8]) -> Result<Option<Value>, String> {
        if !self.reads_json() || bytes.trim_ascii().is_empty() {
            return Ok(None);
        }
        let (v, _) = decode(bytes, BECOMES, Some(SHORT)).map_err(|e| format!("{e:?}"))?;
        self.check_body(Some(&v)).map(|()| Some(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the gate reads of a body is the body: whole where it's short or can decide something.
    #[test]
    fn a_body_reads_as_it_is() {
        let long = "x".repeat(SHORT);
        let body = json!({ "sql": long, "name": "é\n\"", "n": [1, -1, 0.5, 18446744073709551615u64, null, true], "deep": { "a": [{ "b": {} }] }, "": "" });
        let (v, takes) = decode(body.to_string().as_bytes(), BECOMES, Some(SHORT)).unwrap();
        assert_eq!(v, body);
        assert!(takes > 2 * SHORT / 2, "{takes}");
        // A longer field that decides nothing is there, of its kind.
        for (name, value, kind) in [("a", json!([long]), json!([])), ("b", json!({ "x": long }), json!({})), ("c", json!(long), json!(""))] {
            assert_eq!(decode(json!({ name: value }).to_string().as_bytes(), BECOMES, Some(SHORT)).unwrap().0, json!({ name: kind }));
        }
        // The last of two of a name counts, as it does for the routes.
        assert_eq!(decode(br#"{"sql":"a","sql":"b"}"#, BECOMES, Some(SHORT)).unwrap().0, json!({ "sql": "b" }));
        let several = json!({ "statements": [{ "sql": "SELECT ?", "params": [long] }, { "sql": "SELECT 1" }, 3], "read_only": true });
        assert_eq!(decode(several.to_string().as_bytes(), BECOMES, Some(SHORT)).unwrap().0, json!({ "statements": [{ "sql": "SELECT ?" }, { "sql": "SELECT 1" }, 3], "read_only": true }));
        for bad in ["", "{", "{}{}", "{\"a\":1e999}", "[1,]", "{\"sql\":\"\\ud800\"}"] {
            assert_eq!(decode(bad.as_bytes(), BECOMES, Some(SHORT)), Err(Refused::NotJson), "{bad}");
            assert!(serde_json::from_slice::<Value>(bad.as_bytes()).is_err(), "{bad}");
        }
        assert_eq!(decode(br#"{"sql":"abc"}"#, 8, Some(SHORT)), Err(Refused::Room));
    }

    /// One that stops arriving gives its place to who waits for it, whoever's product that is.
    #[tokio::test(start_paused = true)]
    async fn a_body_that_stops_gives_way() {
        use futures::StreamExt as _;
        let room = Room::new(0);
        let (bodies, other, who) = (Arc::new(Bodies::of(&room)), room.product("other", budget::room::LARGEST, budget::room::BODY), |n: &str| Who::new(n, n));
        let part = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![b' '; MOST / 2]))]).chain(futures::stream::pending());
        let (stops, me) = (bodies.clone(), who("usr_1"));
        let stops = tokio::spawn(async move { stops.bytes(&me, Body::from_stream(part), MOST).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        assert!(other.arriving(&who("usr_2"), budget::room::BODY, began + Duration::from_secs(60)).await.is_ok());
        assert!((19..22).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
        assert_eq!((stops.await.unwrap(), bodies.held()), (Err(Unread::Busy), 0));
    }

    /// A body counts until nobody has it. Who has no room waits, and others don't; the operator's is their own.
    #[tokio::test(start_paused = true)]
    async fn a_body_counts_for_as_long_as_it_is_kept() {
        let (bodies, long) = (Bodies::default(), || Body::from(vec![b' '; MOST]));
        let who = |n: usize| Who::new(&format!("usr_{n}"), &format!("usr_{n}"));
        let mut kept = Vec::new();
        for _ in 0..ACCOUNT / MOST {
            kept.push(bodies.bytes(&who(1), long(), MOST).await.unwrap());
        }
        assert_eq!(bodies.bytes(&who(1), long(), MOST).await, Err(Unread::Busy));
        assert_eq!(bodies.bytes(&who(2), long(), MOST).await.unwrap().len(), MOST);
        kept.pop();
        kept.push(bodies.bytes(&who(1), long(), MOST).await.unwrap());
        // Many who take all they can don't take the operator's.
        for n in 3..20 {
            while let Ok(b) = bodies.bytes(&who(n), long(), MOST).await {
                kept.push(b);
            }
        }
        assert!(kept.len() * MOST <= 512 << 20, "{}", kept.len());
        assert_eq!(bodies.bytes(&operator(), long(), MOST).await.unwrap().len(), MOST);
        // And who asks for little has room beside them.
        assert!(bodies.bytes(&who(99), Body::from("{}"), MOST).await.is_ok());
        drop(kept);
        assert_eq!(bodies.held(), 0);
        assert_eq!(bodies.bytes(&who(1), Body::from(vec![b' '; MOST + 1]), MOST).await, Err(Unread::TooLarge));
        assert!(bodies.refusals().busy > 10 && bodies.refusals().too_large == 1);
    }

    /// The longest bodies that products document fit, and by far.
    #[test]
    fn the_longest_bodies_fit() {
        let takes = |b: &str, most: usize| {
            assert!(b.len() <= MOST, "{}", b.len());
            let n = decode(b.as_bytes(), BECOMES, Some(SHORT)).unwrap().1;
            println!("{} kB become {} kB", b.len() >> 10, n >> 10);
            assert!(n < most, "{} bytes become {n}", b.len());
        };
        // SQL that inserts rows, in one text; the same of several statements with their values.
        takes(&json!({ "sql": format!("INSERT INTO t VALUES {}", vec!["(1,'ab')"; 460_000].join(",")) }).to_string(), 5 << 20);
        takes(&json!({ "statements": vec![json!({ "sql": "INSERT INTO t VALUES (?, ?, ?)", "params": vec!["value"; 5000] }); 100] }).to_string(), 1 << 20);
        // A full batch of roll tasks, its messages short and long.
        for body in [40, 4000] {
            takes(&json!(vec![json!({ "topic": "orders", "body": "x".repeat(body), "headers": { "content-type": "application/json" } }); 1000]).to_string(), 12 << 20);
        }
        // A project's secrets, as a file and by name.
        takes(&json!({ "dotenv": "DATABASE_PASSWORD=0123456789abcdef\n".repeat(110_000), "path": "/" }).to_string(), 1 << 20);
        takes(&json!({ "values": (0..60_000).map(|n| (format!("KEY_{n}"), json!("0123456789abcdef"))).collect::<Map<_, _>>() }).to_string(), 1 << 20);
        // A redis command with as many keys and values as it takes, and with few long ones.
        let command: Vec<String> = std::iter::once("MSET".to_string()).chain((0..380_000).map(|n| format!("{n:07}"))).collect();
        takes(&json!({ "command": command }).to_string(), 40 << 20);
        takes(&json!({ "command": ["SET", "k", "x".repeat(4_000_000)] }).to_string(), 5 << 20);
        // A service with all that it can name.
        takes(&json!({ "name": "web", "links": vec![json!({ "kind": "redis", "ref": "rds_0123456789" }); 100] }).to_string(), 1 << 20);
    }

    /// Every field that the gate's code names is in [`READ`]. (One that a product trims decides by what stands behind the blanks.)
    #[test]
    fn what_the_code_names_is_read() {
        let sources = [include_str!("catalog.rs"), include_str!("takes_out.rs"), include_str!("opens.rs"), include_str!("iam_actions.rs"), include_str!("evaluate.rs"), include_str!("guardrails.rs"), include_str!("flow.rs"), include_str!("../../roll-auth/src/mcp.rs")];
        let one = ["spec.get(\"", "b[\"", "b.get(\"", "body[\"", "body.get(\"", "said(\"", "text(\"", "object_at(&[\"", "objects_at(&[\"", "EnvFrom::Body(\"", "CopyFrom::Body(\"", "project_in_body(\"", "path_body(\""];
        let mut named = std::collections::BTreeSet::new();
        for source in sources {
            let code = source.split("\n#[cfg(test)]\n").next().unwrap();
            for mark in one {
                named.extend(code.split(mark).skip(1).filter_map(|rest| rest.split(['"', '.']).next()));
            }
            for fields in code.split("admin_if_field(&[").skip(1) {
                named.extend(fields.split(']').next().unwrap().split('"').skip(1).step_by(2));
            }
        }
        assert!(named.len() > 40, "{named:?}");
        let missing: Vec<_> = named.iter().filter(|n| !READ.contains(n)).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// Every field that decides a route is in [`READ`]: each documented body decides the same when no other field is read.
    #[test]
    fn what_decides_is_read() {
        use crate::catalog::tests::{decided, documented};
        for (method, path, body, want) in documented() {
            let row = crate::catalog::by_path(method, path).unwrap().row;
            let read = decode(body.to_string().as_bytes(), BECOMES, Some(0)).unwrap().0;
            assert_eq!(decided(row, method, &read), want, "{method} {path} {body}: the gate read {read}");
        }
    }
}
