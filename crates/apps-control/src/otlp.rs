//! OpenTelemetry in (OTLP/HTTP, `POST …/v1/traces`, `/v1/logs`, `/v1/metrics`): the export
//! requests as protobuf (what most SDKs send) or as JSON, read into the few fields roll keeps of
//! a span, a log record and a metric's data point. The protobuf reader is a small one of its own
//! (no generated code): it walks the fields it needs and skips the rest, every length bounded by
//! the bytes actually present.

use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// A span, as roll keeps it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    /// Hex, 32 characters.
    pub trace: String,
    /// Hex, 16 characters.
    pub span: String,
    /// Empty for a root span.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    pub name: String,
    /// The emitting service's `service.name` (its resource's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub service: String,
    /// Unix nanoseconds.
    pub start: u64,
    pub end: u64,
    /// `error` when its status said so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    /// Its string, number and boolean attributes (at most 32, each value at most 256 characters).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<(String, String)>,
}

/// Spans, log records or data points one request may carry, and attributes one keeps.
const MAX_SPANS: usize = 10_000;
const MAX_ATTRS: usize = 32;
/// A log record's body, at most.
const MAX_BODY: usize = 8192;
/// A data point's attributes kept (they name its series).
const MAX_POINT_ATTRS: usize = 8;

/// A log record, as roll keeps it (a line of the environment's log).
#[derive(Clone, Debug, PartialEq)]
pub struct LogRecord {
    /// Unix nanoseconds (its own time, else when it was observed).
    pub time: u64,
    /// `trace`, `debug`, `info`, `warn`, `error` or `fatal` (from its severity), or empty.
    pub level: String,
    pub body: String,
    pub trace: String,
    pub span: String,
    pub service: String,
    pub attrs: Vec<(String, String)>,
}

/// A metric's data point, as roll keeps it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Point {
    pub name: String,
    /// `gauge`, `sum` or `histogram`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    /// Unix nanoseconds.
    pub time: u64,
    /// A gauge's or sum's value; a histogram's sum.
    pub value: f64,
    /// A histogram's count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// A sum that counts up from its start (cumulative, monotonic): its rate is what to show.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub counter: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<(String, String)>,
}

/// A severity number's level (OTLP's ranges of four).
fn level_of(n: u64) -> &'static str {
    match n {
        1..=4 => "trace",
        5..=8 => "debug",
        9..=12 => "info",
        13..=16 => "warn",
        17..=20 => "error",
        21..=24 => "fatal",
        _ => "",
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ── protobuf (pprof's reader too, `crate::pprof`) ──

pub(crate) struct Reader<'a> {
    b: &'a [u8],
}

pub(crate) enum Field<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32,
}

impl<'a> Reader<'a> {
    pub(crate) fn varint(&mut self) -> anyhow::Result<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let (&byte, rest) = self.b.split_first().ok_or_else(|| anyhow::anyhow!("a varint runs off the end"))?;
            self.b = rest;
            v |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        anyhow::bail!("a varint over 10 bytes")
    }

    /// Nothing left.
    pub(crate) fn done(&self) -> bool {
        self.b.is_empty()
    }

    fn take(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        anyhow::ensure!(n <= self.b.len(), "a field longer than what's left");
        let (a, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(a)
    }

    /// The next field (its number and value), none at the end.
    pub(crate) fn next(&mut self) -> anyhow::Result<Option<(u64, Field<'a>)>> {
        if self.b.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => Field::Fixed64(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes"))),
            2 => {
                let n = usize::try_from(self.varint()?).map_err(|_| anyhow::anyhow!("a length too big"))?;
                Field::Bytes(self.take(n)?)
            }
            5 => {
                self.take(4)?;
                Field::Fixed32
            }
            w => anyhow::bail!("wire type {w} isn't one OTLP uses"),
        };
        Ok(Some((key >> 3, value)))
    }
}

pub(crate) fn fields(b: &[u8]) -> Reader<'_> {
    Reader { b }
}

/// `AnyValue` as text: a string, an int, a double or a bool (others are left out).
fn any_value(b: &[u8]) -> anyhow::Result<Option<String>> {
    // A oneof: its one field says which it is.
    Ok(match fields(b).next()? {
        Some((1, Field::Bytes(s))) => Some(clip(&String::from_utf8_lossy(s), 256)),
        Some((2, Field::Varint(v))) => Some((v != 0).to_string()),
        Some((3, Field::Varint(v))) => Some((v as i64).to_string()),
        Some((4, Field::Fixed64(v))) => Some(f64::from_bits(v).to_string()),
        _ => None,
    })
}

/// `KeyValue`.
fn key_value(b: &[u8]) -> anyhow::Result<Option<(String, String)>> {
    let (mut key, mut value) = (None, None);
    let mut r = fields(b);
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (1, Field::Bytes(k)) => key = Some(clip(&String::from_utf8_lossy(k), 128)),
            (2, Field::Bytes(v)) => value = any_value(v)?,
            _ => {}
        }
    }
    Ok(key.zip(value))
}

fn span(b: &[u8], service: &str) -> anyhow::Result<Span> {
    let mut s = Span { trace: String::new(), span: String::new(), parent: String::new(), name: String::new(), service: service.to_string(), start: 0, end: 0, error: false, attrs: Vec::new() };
    let mut r = fields(b);
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (1, Field::Bytes(v)) => s.trace = hex(v),
            (2, Field::Bytes(v)) => s.span = hex(v),
            (4, Field::Bytes(v)) => s.parent = hex(v),
            (5, Field::Bytes(v)) => s.name = clip(&String::from_utf8_lossy(v), 256),
            (7, Field::Fixed64(v)) => s.start = v,
            (8, Field::Fixed64(v)) => s.end = v,
            (9, Field::Bytes(v)) if s.attrs.len() < MAX_ATTRS => s.attrs.extend(key_value(v)?),
            // Status: its code (field 3) 2 is an error.
            (15, Field::Bytes(v)) => {
                let mut st = fields(v);
                while let Some((sn, sf)) = st.next()? {
                    if let (3, Field::Varint(2)) = (sn, sf) {
                        s.error = true;
                    }
                }
            }
            _ => {}
        }
    }
    anyhow::ensure!(s.trace.len() == 32 && s.span.len() == 16 && (s.parent.is_empty() || s.parent.len() == 16), "a span without its trace or span id, or with a malformed parent");
    Ok(s)
}

/// Each item of a protobuf export request (`ResourceSpans`, `ResourceLogs`, `ResourceMetrics`
/// at field 1; their resource at 1, their scopes at 2, and the scope's items at 2), with its
/// resource's `service.name`.
fn each_item<'a>(b: &'a [u8], mut f: impl FnMut(&str, &'a [u8]) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let mut r = fields(b);
    while let Some((n, fl)) = r.next()? {
        let (1, Field::Bytes(rs)) = (n, fl) else { continue };
        let mut service = String::new();
        let mut scopes = Vec::new();
        let mut rr = fields(rs);
        while let Some((rn, rf)) = rr.next()? {
            match (rn, rf) {
                (1, Field::Bytes(res)) => {
                    let mut attrs = fields(res);
                    while let Some((an, af)) = attrs.next()? {
                        if let (1, Field::Bytes(kv)) = (an, af)
                            && let Some((k, v)) = key_value(kv)?
                            && k == "service.name"
                        {
                            service = v;
                        }
                    }
                }
                (2, Field::Bytes(ss)) => scopes.push(ss),
                _ => {}
            }
        }
        for ss in scopes {
            let mut sr = fields(ss);
            while let Some((sn, sf)) = sr.next()? {
                if let (2, Field::Bytes(item)) = (sn, sf) {
                    f(&service, item)?;
                }
            }
        }
    }
    Ok(())
}

/// The spans of a protobuf `ExportTraceServiceRequest`.
/// An OTLP/HTTP traces request's spans: gzip taken off first (at most 8 MiB after it), then
/// protobuf or JSON (roll previews' intake reads its services' spans this way).
pub fn spans_of_request(body: &[u8], json: bool, gzip: bool) -> anyhow::Result<Vec<Span>> {
    use std::io::Read;
    const MAX: u64 = 8 << 20;
    let mut raw = Vec::new();
    let body: &[u8] = if gzip {
        flate2::read::GzDecoder::new(body).take(MAX + 1).read_to_end(&mut raw).map_err(|e| anyhow::anyhow!("its gzip: {e}"))?;
        anyhow::ensure!(raw.len() as u64 <= MAX, "traces are at most 8 MiB a request");
        &raw
    } else {
        body
    };
    if json {
        from_json(body)
    } else {
        from_protobuf(body)
    }
}

pub fn from_protobuf(b: &[u8]) -> anyhow::Result<Vec<Span>> {
    let mut out = Vec::new();
    each_item(b, |service, sp| {
        anyhow::ensure!(out.len() < MAX_SPANS, "over {MAX_SPANS} spans in one request");
        out.push(span(sp, service)?);
        Ok(())
    })?;
    Ok(out)
}

/// The log records of a protobuf `ExportLogsServiceRequest`.
pub fn logs_from_protobuf(b: &[u8]) -> anyhow::Result<Vec<LogRecord>> {
    let mut out = Vec::new();
    each_item(b, |service, lr| {
        anyhow::ensure!(out.len() < MAX_SPANS, "over {MAX_SPANS} log records in one request");
        let mut l = LogRecord { time: 0, level: String::new(), body: String::new(), trace: String::new(), span: String::new(), service: service.to_string(), attrs: Vec::new() };
        let (mut observed, mut text) = (0, String::new());
        let mut r = fields(lr);
        while let Some((n, f)) = r.next()? {
            match (n, f) {
                (1, Field::Fixed64(t)) => l.time = t,
                (11, Field::Fixed64(t)) => observed = t,
                (2, Field::Varint(sev)) => l.level = level_of(sev).to_string(),
                (3, Field::Bytes(t)) => text = clip(&String::from_utf8_lossy(t), 16).to_ascii_lowercase(),
                // A string body whole (to its bound); another kind as its text.
                (5, Field::Bytes(v)) => {
                    l.body = match fields(v).next()? {
                        Some((1, Field::Bytes(s))) => clip(&String::from_utf8_lossy(s), MAX_BODY),
                        _ => any_value(v)?.unwrap_or_default(),
                    }
                }
                (6, Field::Bytes(v)) if l.attrs.len() < MAX_ATTRS => l.attrs.extend(key_value(v)?),
                (9, Field::Bytes(v)) if v.len() == 16 => l.trace = hex(v),
                (10, Field::Bytes(v)) if v.len() == 8 => l.span = hex(v),
                _ => {}
            }
        }
        if l.time == 0 {
            l.time = observed;
        }
        if l.level.is_empty() {
            l.level = normal_level(&text);
        }
        out.push(l);
        Ok(())
    })?;
    Ok(out)
}

/// A severity's text as one of roll's levels.
fn normal_level(t: &str) -> String {
    match t.trim().to_ascii_lowercase().as_str() {
        "trace" => "trace",
        "debug" => "debug",
        "info" | "information" => "info",
        "warn" | "warning" => "warn",
        "error" | "err" => "error",
        "fatal" | "critical" | "crit" => "fatal",
        _ => "",
    }
    .to_string()
}

/// A data point's time, value (a histogram's sum), a histogram's count, and its attributes.
struct Read {
    time: u64,
    value: Option<f64>,
    count: Option<u64>,
    attrs: Vec<(String, String)>,
}

/// A number data point (`as_double` 4 or `as_int` 6; attributes at 7) or a histogram's (count 4,
/// sum 5; attributes at 9).
fn number_point(b: &[u8], attrs_field: u64) -> anyhow::Result<Read> {
    let (mut time, mut value, mut count, mut attrs) = (0, None, None, Vec::new());
    let mut r = fields(b);
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (3, Field::Fixed64(t)) => time = t,
            (4, Field::Fixed64(v)) if attrs_field == 7 => value = Some(f64::from_bits(v)),
            (6, Field::Fixed64(v)) if attrs_field == 7 => value = Some(v as i64 as f64),
            // A histogram point: its count (4) and sum (5).
            (4, Field::Fixed64(c)) if attrs_field == 9 => count = Some(c),
            (5, Field::Fixed64(v)) if attrs_field == 9 => value = Some(f64::from_bits(v)),
            (n, Field::Bytes(kv)) if n == attrs_field && attrs.len() < MAX_POINT_ATTRS => attrs.extend(key_value(kv)?),
            _ => {}
        }
    }
    Ok(Read { time, value, count, attrs })
}

/// The data points of a protobuf `ExportMetricsServiceRequest`: gauges, sums and histograms
/// (exponential histograms and summaries are left out).
pub fn metrics_from_protobuf(b: &[u8]) -> anyhow::Result<Vec<Point>> {
    let mut out = Vec::new();
    each_item(b, |_, m| {
        let (mut name, mut unit) = (String::new(), String::new());
        let mut kinds = Vec::new();
        let mut r = fields(m);
        while let Some((n, f)) = r.next()? {
            match (n, f) {
                (1, Field::Bytes(v)) => name = clip(&String::from_utf8_lossy(v), 128),
                (3, Field::Bytes(v)) => unit = clip(&String::from_utf8_lossy(v), 32),
                (5, Field::Bytes(v)) => kinds.push(("gauge", v)),
                (7, Field::Bytes(v)) => kinds.push(("sum", v)),
                (9, Field::Bytes(v)) => kinds.push(("histogram", v)),
                _ => {}
            }
        }
        for (kind, body) in kinds {
            // A sum's temporality (2: 2 is cumulative) and monotonicity (3).
            let (mut cumulative, mut monotonic) = (false, false);
            let mut points = Vec::new();
            let mut k = fields(body);
            while let Some((n, f)) = k.next()? {
                match (n, f) {
                    (1, Field::Bytes(p)) => points.push(p),
                    (2, Field::Varint(t)) => cumulative = t == 2,
                    (3, Field::Varint(m)) => monotonic = m != 0,
                    _ => {}
                }
            }
            for p in points {
                anyhow::ensure!(out.len() < MAX_SPANS, "over {MAX_SPANS} data points in one request");
                let Read { time, value, count, attrs } = number_point(p, if kind == "histogram" { 9 } else { 7 })?;
                let Some(value) = value.filter(|v| v.is_finite()) else { continue };
                out.push(Point { name: name.clone(), kind: kind.into(), unit: unit.clone(), time, value, count, counter: kind == "sum" && cumulative && monotonic, attrs });
            }
        }
        Ok(())
    })?;
    Ok(out)
}

// ── JSON (OTLP/HTTP's JSON encoding: ids in hex, nanoseconds as strings or numbers) ──
//
// Read straight into the few fields roll keeps, never into a `serde_json::Value` (an 8 MiB body of
// `[0,0,…]` is 4 million of them). Everything else is skipped as it's read (`IgnoredAny`), each
// list is turned into what roll keeps as it's read, attributes past the ones kept are skipped, and
// the spans, log records and data points kept count against `MAX_SPANS` for the whole request. A
// value of the wrong kind reads as `serde_json::Value`'s indexing would read it: as nothing.

thread_local! {
    /// Spans, log records or data points kept so far in the request being read on this thread.
    static KEPT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Room for one more span, log record or data point in this request.
fn room(what: &str) -> Result<(), String> {
    match KEPT.get() {
        n if n >= MAX_SPANS => Err(format!("over {MAX_SPANS} {what} in one request")),
        _ => Ok(()),
    }
}

fn keep() {
    KEPT.set(KEPT.get() + 1);
}

/// Arrays and objects in one another, at most: serde_json's own limit (`Value` read no deeper).
/// Checked before reading, since what's skipped is skipped without recursing (serde_json holds a
/// byte a level then, and reads to the end before it fails).
const MAX_DEPTH: usize = 127;

/// Whether `body` nests no deeper than [`MAX_DEPTH`] (as far as it reads as JSON).
fn shallow(body: &[u8]) -> bool {
    let (mut depth, mut text, mut escaped) = (0usize, false, false);
    for &c in body {
        match c {
            _ if escaped => escaped = false,
            b'\\' if text => escaped = true,
            b'"' => text = !text,
            _ if text => {}
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return false;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// A JSON request read as `T` (an object; anything else reads as an empty request).
fn read_json<T: Default + DeserializeOwned>(body: &[u8]) -> anyhow::Result<T> {
    anyhow::ensure!(shallow(body), "its JSON: nested deeper than {MAX_DEPTH} levels");
    KEPT.set(0);
    let read = serde_json::from_slice::<Obj<T>>(body).map_err(|e| anyhow::anyhow!("its JSON: {e}"));
    KEPT.set(0);
    Ok(read?.0)
}

/// A JSON value as one of the shapes below reads it: an object (`map`), an array (`seq`), or
/// anything else as nothing. What isn't kept is skipped as it's read.
trait Shape: Default {
    fn map<'de, A: MapAccess<'de>>(mut map: A) -> Result<Self, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Self::default())
    }

    fn seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Self::default())
    }
}

struct ShapeOf<T>(std::marker::PhantomData<T>);

impl<'de, T: Shape> Visitor<'de> for ShapeOf<T> {
    type Value = T;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_i64<E>(self, _: i64) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_u64<E>(self, _: u64) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_f64<E>(self, _: f64) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_str<E>(self, _: &str) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_unit<E>(self) -> Result<T, E> {
        Ok(T::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
        T::map(map)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<T, A::Error> {
        T::seq(seq)
    }
}

/// An object read as `T` (its own fields, the rest skipped).
#[derive(Default)]
struct Obj<T>(T);

impl<T: Default + DeserializeOwned> Shape for Obj<T> {
    fn map<'de, A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> {
        T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Obj)
    }
}

impl<'de, T: Default + DeserializeOwned> Deserialize<'de> for Obj<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ShapeOf(std::marker::PhantomData))
    }
}

/// An item of a list, turned into what roll keeps of it as soon as it's read.
trait Item: Default + DeserializeOwned {
    type Out;
    fn take(self, out: &mut Vec<Self::Out>) -> Result<(), String>;
}

/// A list, as what roll keeps of its items.
struct List<T: Item>(Vec<T::Out>);

impl<T: Item> Default for List<T> {
    fn default() -> Self {
        List(Vec::new())
    }
}

impl<T: Item> Shape for List<T> {
    fn seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        let mut out = Vec::new();
        while let Some(Obj(item)) = seq.next_element::<Obj<T>>()? {
            item.take(&mut out).map_err(serde::de::Error::custom)?;
        }
        Ok(List(out))
    }
}

impl<'de, T: Item> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ShapeOf(std::marker::PhantomData))
    }
}

/// A string, number or boolean (an object or array: `Other`, skipped).
#[derive(Default)]
enum Scalar {
    #[default]
    Null,
    Str(String),
    U64(u64),
    I64(i64),
    F64(f64),
    Bool(bool),
    Other,
}

impl Scalar {
    fn str(&self) -> Option<&str> {
        match self {
            Scalar::Str(s) => Some(s),
            _ => None,
        }
    }

    fn u64(&self) -> Option<u64> {
        match *self {
            Scalar::U64(n) => Some(n),
            Scalar::I64(n) => u64::try_from(n).ok(),
            _ => None,
        }
    }

    fn f64(&self) -> Option<f64> {
        match *self {
            Scalar::U64(n) => Some(n as f64),
            Scalar::I64(n) => Some(n as f64),
            Scalar::F64(n) => Some(n),
            _ => None,
        }
    }

    /// An integer equal to `n` (as `Value == n`: never a float).
    fn is_int(&self, n: i64) -> bool {
        match *self {
            Scalar::U64(v) => i64::try_from(v) == Ok(n),
            Scalar::I64(v) => v == n,
            _ => false,
        }
    }

    /// An int64 as a string or a number (nanoseconds, a severity), read as unsigned; 0 if neither.
    fn nanos(&self) -> u64 {
        self.u64().or_else(|| self.str().and_then(|s| s.parse().ok())).unwrap_or(0)
    }

    /// An int64 as a string or a number, signed (an attribute's `intValue`, as protobuf's); 0 if
    /// neither.
    fn int(&self) -> i64 {
        match *self {
            Scalar::I64(n) => n,
            Scalar::U64(n) => i64::try_from(n).unwrap_or(0),
            _ => self.str().and_then(|s| s.parse().ok()).unwrap_or(0),
        }
    }

    /// A number, or a string of one.
    fn number(&self) -> Option<f64> {
        self.f64().or_else(|| self.str().and_then(|s| s.parse().ok()))
    }
}

struct ScalarVisitor;

impl<'de> Visitor<'de> for ScalarVisitor {
    type Value = Scalar;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Scalar, E> {
        Ok(Scalar::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Scalar, E> {
        Ok(Scalar::I64(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Scalar, E> {
        Ok(Scalar::U64(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Scalar, E> {
        Ok(Scalar::F64(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Scalar, E> {
        Ok(Scalar::Str(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Scalar, E> {
        Ok(Scalar::Str(v))
    }

    fn visit_unit<E>(self) -> Result<Scalar, E> {
        Ok(Scalar::Null)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Scalar, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Scalar::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Scalar, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Scalar::Other)
    }
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ScalarVisitor)
    }
}

/// `AnyValue`.
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AnyValue {
    string_value: Scalar,
    bool_value: Scalar,
    int_value: Scalar,
    double_value: Scalar,
}

impl AnyValue {
    /// As text: a string (at most `max` characters), a bool, an int or a double.
    fn text(&self, max: usize) -> Option<String> {
        if let Some(s) = self.string_value.str() {
            return Some(clip(s, max));
        }
        if let Scalar::Bool(b) = self.bool_value {
            return Some(b.to_string());
        }
        if !matches!(self.int_value, Scalar::Null) {
            return Some(self.int_value.int().to_string());
        }
        self.double_value.f64().map(|d| d.to_string())
    }
}

/// `KeyValue`.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct KeyValue {
    key: Scalar,
    value: Obj<AnyValue>,
}

impl KeyValue {
    fn pair(&self) -> Option<(String, String)> {
        Some((clip(self.key.str()?, 128), self.value.0.text(256)?))
    }
}

/// An attribute list: the first `N` items, those that are a key and a value kept; the rest skipped.
#[derive(Default)]
struct Attrs<const N: usize>(Vec<(String, String)>);

impl<const N: usize> Shape for Attrs<N> {
    fn seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        let mut out = Vec::new();
        for _ in 0..N {
            let Some(Obj(kv)) = seq.next_element::<Obj<KeyValue>>()? else { return Ok(Attrs(out)) };
            out.extend(kv.pair());
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Attrs(out))
    }
}

impl<'de, const N: usize> Deserialize<'de> for Attrs<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ShapeOf(std::marker::PhantomData))
    }
}

/// A resource's attributes, as its `service.name` (the first one so named; the rest skipped).
#[derive(Default)]
struct ServiceName(String);

impl Shape for ServiceName {
    fn seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        let mut service = String::new();
        while let Some(Obj(kv)) = seq.next_element::<Obj<KeyValue>>()? {
            if kv.key.str() == Some("service.name") {
                service = kv.value.0.text(256).unwrap_or_default();
                break;
            }
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(ServiceName(service))
    }
}

impl<'de> Deserialize<'de> for ServiceName {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ShapeOf(std::marker::PhantomData))
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Resource {
    attributes: ServiceName,
}

/// A list of groups (resources, scopes, metrics), as their items.
macro_rules! group {
    ($name:ident { $($field:ident: $ty:ty),* } -> $out:ty, |$this:ident| $finish:expr) => {
        #[derive(Default, serde::Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct $name {
            $($field: $ty),*
        }

        impl Item for $name {
            type Out = $out;
            fn take(self, out: &mut Vec<$out>) -> Result<(), String> {
                let $this = self;
                out.extend($finish);
                Ok(())
            }
        }
    };
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Status {
    code: Scalar,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct JsonSpan {
    trace_id: Scalar,
    span_id: Scalar,
    parent_span_id: Scalar,
    name: Scalar,
    start_time_unix_nano: Scalar,
    end_time_unix_nano: Scalar,
    status: Obj<Status>,
    attributes: Attrs<MAX_ATTRS>,
}

impl Item for JsonSpan {
    type Out = Span;

    fn take(self, out: &mut Vec<Span>) -> Result<(), String> {
        room("spans")?;
        let id = |v: &Scalar| v.str().unwrap_or("").to_ascii_lowercase();
        let code = &self.status.0.code;
        let s = Span {
            trace: id(&self.trace_id),
            span: id(&self.span_id),
            parent: id(&self.parent_span_id),
            name: clip(self.name.str().unwrap_or(""), 256),
            service: String::new(),
            start: self.start_time_unix_nano.nanos(),
            end: self.end_time_unix_nano.nanos(),
            error: code.is_int(2) || code.str() == Some("STATUS_CODE_ERROR"),
            attrs: self.attributes.0,
        };
        let hexish = |x: &str, n: usize| x.len() == n && x.bytes().all(|b| b.is_ascii_hexdigit());
        if !(hexish(&s.trace, 32) && hexish(&s.span, 16) && (s.parent.is_empty() || hexish(&s.parent, 16))) {
            return Err("a span without its trace or span id, or with a malformed parent".into());
        }
        keep();
        out.push(s);
        Ok(())
    }
}

group!(ScopeSpans { spans: List<JsonSpan> } -> Span, |s| s.spans.0);
group!(ResourceSpans { resource: Obj<Resource>, scope_spans: List<ScopeSpans> } -> Span, |r| {
    let service = r.resource.0.attributes.0;
    r.scope_spans.0.into_iter().map(|s| Span { service: service.clone(), ..s }).collect::<Vec<_>>()
});
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TracesRequest {
    resource_spans: List<ResourceSpans>,
}

/// The spans of a JSON `ExportTraceServiceRequest`.
pub fn from_json(body: &[u8]) -> anyhow::Result<Vec<Span>> {
    Ok(read_json::<TracesRequest>(body)?.resource_spans.0)
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct JsonLog {
    time_unix_nano: Scalar,
    observed_time_unix_nano: Scalar,
    severity_number: Scalar,
    severity_text: Scalar,
    body: Obj<AnyValue>,
    attributes: Attrs<MAX_ATTRS>,
    trace_id: Scalar,
    span_id: Scalar,
}

impl Item for JsonLog {
    type Out = LogRecord;

    fn take(self, out: &mut Vec<LogRecord>) -> Result<(), String> {
        room("log records")?;
        let id = |v: &Scalar, n: usize| v.str().map(str::to_ascii_lowercase).filter(|x| x.len() == n && x.bytes().all(|b| b.is_ascii_hexdigit())).unwrap_or_default();
        let level = match level_of(self.severity_number.nanos()) {
            "" => normal_level(self.severity_text.str().unwrap_or("")),
            l => l.to_string(),
        };
        let time = match self.time_unix_nano.nanos() {
            0 => self.observed_time_unix_nano.nanos(),
            t => t,
        };
        let body = self.body.0.text(MAX_BODY).unwrap_or_default();
        keep();
        out.push(LogRecord { time, level, body, trace: id(&self.trace_id, 32), span: id(&self.span_id, 16), service: String::new(), attrs: self.attributes.0 });
        Ok(())
    }
}

group!(ScopeLogs { log_records: List<JsonLog> } -> LogRecord, |s| s.log_records.0);
group!(ResourceLogs { resource: Obj<Resource>, scope_logs: List<ScopeLogs> } -> LogRecord, |r| {
    let service = r.resource.0.attributes.0;
    r.scope_logs.0.into_iter().map(|l| LogRecord { service: service.clone(), ..l }).collect::<Vec<_>>()
});
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LogsRequest {
    resource_logs: List<ResourceLogs>,
}

/// The log records of a JSON `ExportLogsServiceRequest`.
pub fn logs_from_json(body: &[u8]) -> anyhow::Result<Vec<LogRecord>> {
    Ok(read_json::<LogsRequest>(body)?.resource_logs.0)
}

/// A data point: a gauge's or sum's (`Number`) or a histogram's (`Histogram`).
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct JsonPoint {
    time_unix_nano: Scalar,
    as_double: Scalar,
    as_int: Scalar,
    sum: Scalar,
    count: Scalar,
    attributes: Attrs<MAX_POINT_ATTRS>,
}

impl JsonPoint {
    /// Its time, value, count and attributes (its metric's name, kind and unit come after); none
    /// if its value isn't a finite number.
    fn take(self, histogram: bool, out: &mut Vec<Point>) -> Result<(), String> {
        room("data points")?;
        let (value, count) = if histogram { (self.sum.number(), self.count.number().map(|c| c as u64)) } else { (self.as_double.number().or_else(|| self.as_int.number()), None) };
        let Some(value) = value.filter(|v| v.is_finite()) else { return Ok(()) };
        keep();
        out.push(Point { name: String::new(), kind: String::new(), unit: String::new(), time: self.time_unix_nano.nanos(), value, count, counter: false, attrs: self.attributes.0 });
        Ok(())
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(transparent)]
struct Number(JsonPoint);

impl Item for Number {
    type Out = Point;

    fn take(self, out: &mut Vec<Point>) -> Result<(), String> {
        self.0.take(false, out)
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(transparent)]
struct Histogram(JsonPoint);

impl Item for Histogram {
    type Out = Point;

    fn take(self, out: &mut Vec<Point>) -> Result<(), String> {
        self.0.take(true, out)
    }
}

/// A gauge, sum or histogram.
#[derive(serde::Deserialize)]
#[serde(default, rename_all = "camelCase", bound = "P: Item")]
struct Kind<P: Item> {
    data_points: List<P>,
    aggregation_temporality: Scalar,
    is_monotonic: Scalar,
}

impl<P: Item> Default for Kind<P> {
    fn default() -> Self {
        Kind { data_points: List::default(), aggregation_temporality: Scalar::Null, is_monotonic: Scalar::Null }
    }
}

impl<P: Item> Kind<P> {
    fn cumulative(&self) -> bool {
        self.aggregation_temporality.is_int(2) || self.aggregation_temporality.str() == Some("AGGREGATION_TEMPORALITY_CUMULATIVE")
    }
}

group!(Metric { name: Scalar, unit: Scalar, gauge: Obj<Kind<Number>>, sum: Obj<Kind<Number>>, histogram: Obj<Kind<Histogram>> } -> Point, |m| {
    let (name, unit) = (clip(m.name.str().unwrap_or(""), 128), clip(m.unit.str().unwrap_or(""), 32));
    let counter = m.sum.0.cumulative() && matches!(m.sum.0.is_monotonic, Scalar::Bool(true));
    let kinds = [("gauge", m.gauge.0.data_points.0, false), ("sum", m.sum.0.data_points.0, counter), ("histogram", m.histogram.0.data_points.0, false)];
    kinds
        .into_iter()
        .flat_map(|(kind, points, counter)| points.into_iter().map(move |p| (kind, p, counter)))
        .map(|(kind, p, counter)| Point { name: name.clone(), kind: kind.into(), unit: unit.clone(), counter, ..p })
        .collect::<Vec<_>>()
});
group!(ScopeMetrics { metrics: List<Metric> } -> Point, |s| s.metrics.0);
group!(ResourceMetrics { scope_metrics: List<ScopeMetrics> } -> Point, |r| r.scope_metrics.0);
#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MetricsRequest {
    resource_metrics: List<ResourceMetrics>,
}

/// The data points of a JSON `ExportMetricsServiceRequest`.
pub fn metrics_from_json(body: &[u8]) -> anyhow::Result<Vec<Point>> {
    Ok(read_json::<MetricsRequest>(body)?.resource_metrics.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A protobuf field: its key, then its value.
    fn field(n: u64, wire: u64, value: &[u8]) -> Vec<u8> {
        let mut out = varint(n << 3 | wire);
        if wire == 2 {
            out.extend(varint(value.len() as u64));
        }
        out.extend_from_slice(value);
        out
    }

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    fn kv(k: &str, s: &str) -> Vec<u8> {
        [field(1, 2, k.as_bytes()), field(2, 2, &field(1, 2, s.as_bytes()))].concat()
    }

    #[test]
    fn a_protobuf_request_reads_as_its_spans() {
        let sp = [
            field(1, 2, &[0xab; 16]),
            field(2, 2, &[0xcd; 8]),
            field(5, 2, b"GET /items"),
            field(7, 1, &1_000u64.to_le_bytes()),
            field(8, 1, &5_000u64.to_le_bytes()),
            field(9, 2, &kv("http.route", "/items")),
            field(15, 2, &field(3, 0, &[2])),
            field(99, 2, b"an unknown field is skipped"),
        ]
        .concat();
        let resource = field(1, 2, &kv("service.name", "api"));
        let rs = [field(1, 2, &resource), field(2, 2, &field(2, 2, &sp))].concat();
        let spans = from_protobuf(&field(1, 2, &rs)).unwrap();
        assert_eq!(spans.len(), 1);
        let s = &spans[0];
        assert_eq!((s.trace.as_str(), s.span.as_str(), s.name.as_str(), s.service.as_str(), s.start, s.end, s.error), ("ab".repeat(16).as_str(), "cd".repeat(8).as_str(), "GET /items", "api", 1_000, 5_000, true));
        assert_eq!(s.attrs, vec![("http.route".to_string(), "/items".to_string())]);
        // A length past the end, or a 2 GiB claim in a few bytes, is refused, not allocated.
        assert!(from_protobuf(&[0x0a, 0xff, 0xff, 0xff, 0xff, 0x07]).is_err());
        // Logs and metrics, read as roll keeps them.
        let body = field(1, 2, b"payment failed");
        let lr = [field(1, 1, &7u64.to_le_bytes()), field(2, 0, &[17]), field(5, 2, &body), field(6, 2, &kv("order", "42")), field(9, 2, &[0xab; 16]), field(10, 2, &[0xcd; 8])].concat();
        let rl = [field(1, 2, &field(1, 2, &kv("service.name", "api"))), field(2, 2, &field(2, 2, &lr))].concat();
        let logs = logs_from_protobuf(&field(1, 2, &rl)).unwrap();
        assert_eq!(logs, vec![LogRecord { time: 7, level: "error".into(), body: "payment failed".into(), trace: "ab".repeat(16), span: "cd".repeat(8), service: "api".into(), attrs: vec![("order".into(), "42".into())] }]);
        // A cumulative monotonic sum (a counter) of 12, and a histogram's sum and count.
        let np = [field(3, 1, &9u64.to_le_bytes()), field(6, 1, &12u64.to_le_bytes()), field(7, 2, &kv("route", "/"))].concat();
        let sum = [field(1, 2, &np), field(2, 0, &[2]), field(3, 0, &[1])].concat();
        let hp = [field(3, 1, &9u64.to_le_bytes()), field(4, 1, &3u64.to_le_bytes()), field(5, 1, &1.5f64.to_bits().to_le_bytes())].concat();
        let metrics = [field(2, 2, &[field(1, 2, b"requests"), field(7, 2, &sum)].concat()), field(2, 2, &[field(1, 2, b"latency"), field(3, 2, b"s"), field(9, 2, &field(1, 2, &hp))].concat())].concat();
        let rm = [field(1, 2, &field(1, 2, &kv("service.name", "api"))), field(2, 2, &metrics)].concat();
        let points = metrics_from_protobuf(&field(1, 2, &rm)).unwrap();
        assert_eq!((points[0].name.as_str(), points[0].value, points[0].counter, points[0].attrs.clone()), ("requests", 12.0, true, vec![("route".to_string(), "/".to_string())]));
        assert_eq!((points[1].kind.as_str(), points[1].unit.as_str(), points[1].value, points[1].count), ("histogram", "s", 1.5, Some(3)));
        // JSON, too.
        let v = serde_json::json!({ "resourceSpans": [{ "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "web" } }] },
            "scopeSpans": [{ "spans": [{ "traceId": "AB".repeat(16), "spanId": "cd".repeat(8), "parentSpanId": "", "name": "render", "startTimeUnixNano": "10", "endTimeUnixNano": 30, "attributes": [{ "key": "n", "value": { "intValue": "3" } }, { "key": "d", "value": { "intValue": "-2" } }, { "key": "e", "value": { "intValue": -5 } }] }] }] }] });
        let spans = from_json(v.to_string().as_bytes()).unwrap();
        assert_eq!((spans[0].trace.as_str(), spans[0].service.as_str(), spans[0].end - spans[0].start, spans[0].attrs.clone()), ("ab".repeat(16).as_str(), "web", 20, vec![("n".to_string(), "3".to_string()), ("d".to_string(), "-2".to_string()), ("e".to_string(), "-5".to_string())]));
    }

    /// Bytes this thread's allocations hold, and the most they held since `PEAK` was reset.
    struct Counting;

    thread_local! {
        static NOW: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
        static PEAK: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    }

    fn held(by: isize) {
        let _ = NOW.try_with(|n| {
            n.set(n.get() + by);
            let _ = PEAK.try_with(|p| p.set(p.get().max(n.get())));
        });
    }

    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
            held(l.size() as isize);
            unsafe { std::alloc::System.alloc(l) }
        }

        unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
            held(-(l.size() as isize));
            unsafe { std::alloc::System.dealloc(p, l) }
        }

        unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, size: usize) -> *mut u8 {
            held(size as isize - l.size() as isize);
            unsafe { std::alloc::System.realloc(p, l, size) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// What `f` returns, the most it held at once (bytes, on this thread) and how long it took.
    fn measured<T>(f: impl FnOnce() -> T) -> (T, usize, std::time::Duration) {
        let base = NOW.get();
        PEAK.set(base);
        let at = std::time::Instant::now();
        let out = f();
        (out, (PEAK.get() - base) as usize, at.elapsed())
    }

    /// An 8 MiB body: `head`, `item` repeated, `tail`.
    fn filled(head: &str, item: &str, tail: &str) -> Vec<u8> {
        let mut b = head.as_bytes().to_vec();
        while b.len() + item.len() + tail.len() <= 8 << 20 {
            b.extend_from_slice(item.as_bytes());
        }
        b.extend_from_slice(tail.as_bytes());
        b
    }

    /// 8 MiB of JSON is read without being held as `serde_json::Value`s (`[0,0,…]` was 192 MiB
    /// of them): what isn't kept is skipped as it's read.
    #[test]
    fn an_8_mib_json_export_holds_what_it_keeps() {
        const MIB: usize = 1 << 20;
        let zeros = filled("[0", ",0", "]");
        let (read, peak, took) = measured(|| (from_json(&zeros).map(|s| s.len()).ok(), logs_from_json(&zeros).map(|l| l.len()).ok(), metrics_from_json(&zeros).map(|p| p.len()).ok()));
        eprintln!("[0,0,…]: {peak} bytes at most, {took:?}");
        assert_eq!(read, (Some(0), Some(0), Some(0)), "not an export: nothing in it");
        assert!(peak < MIB, "{peak} bytes");
        let spans = filled(r#"{"resourceSpans":[0"#, ",0", "]}");
        let (read, peak, took) = measured(|| from_json(&spans).map(|s| s.len()).ok());
        eprintln!(r#"{{"resourceSpans":[0,0,…]}}: {peak} bytes at most, {took:?}"#);
        assert_eq!(read, Some(0));
        assert!(peak < MIB, "{peak} bytes");
        // Attributes past the 32 kept are skipped, not held.
        let attrs = filled(&format!(r#"{{"resourceSpans":[{{"scopeSpans":[{{"spans":[{{"traceId":"{}","spanId":"{}","attributes":[{{}}"#, "ab".repeat(16), "cd".repeat(8)), ",{}", "]}]}]}]}");
        let (read, peak, took) = measured(|| from_json(&attrs).map(|s| (s.len(), s[0].attrs.len())).ok());
        eprintln!("a span's 2.8M attributes: {peak} bytes at most, {took:?}");
        assert_eq!(read, Some((1, 0)));
        assert!(peak < MIB, "{peak} bytes");
        // Nesting past serde_json's limit is refused before anything is read, wherever it is.
        let deep = filled(r#"{"resourceSpans":[{"x":"[{\"\\","y":"#, "[", "");
        let (read, peak, took) = measured(|| from_json(&deep).map_err(|e| e.to_string()));
        eprintln!("[[[[…: {peak} bytes at most, {took:?}");
        assert!(read.as_ref().is_err_and(|e| e.contains("nested deeper than 127")), "{read:?}");
        assert!(peak < MIB, "{peak} bytes");
        let fine = format!(r#"{{"x":"[[[[","y":{}{}}}"#, "[".repeat(126), "]".repeat(126));
        assert_eq!(from_json(fine.as_bytes()).map(|s| s.len()).ok(), Some(0), "127 levels, brackets in a string don't count");
    }

    /// 10,000 spans a request, counted across its resources and scopes; one more is refused.
    #[test]
    fn a_json_export_keeps_at_most_10000_spans() {
        let span = format!(r#"{{"traceId":"{}","spanId":"{}","name":"q","attributes":[{}]}}"#, "ab".repeat(16), "cd".repeat(8), vec![r#"{"key":"k","value":{"intValue":1}}"#; 40].join(","));
        let request = |first: usize, second: usize| {
            let scope = |n: usize| format!(r#"{{"spans":[{}]}}"#, vec![span.as_str(); n].join(","));
            format!(r#"{{"resourceSpans":[{{"scopeSpans":[{}]}},{{"scopeSpans":[{}]}}]}}"#, scope(first), scope(second))
        };
        let spans = from_json(request(5_000, 5_000).as_bytes()).unwrap();
        assert_eq!((spans.len(), spans[9_999].attrs.len()), (10_000, MAX_ATTRS));
        let over = from_json(request(5_000, 5_001).as_bytes()).unwrap_err().to_string();
        assert!(over.contains("over 10000 spans in one request"), "{over}");
    }
}

