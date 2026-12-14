//! OTLP's protobuf encoding (`application/x-protobuf`), written from the same OTLP JSON a JSON
//! target is sent, so the two encodings can't drift: [`encode`] turns an
//! `ExportLogsServiceRequest` or `ExportMetricsServiceRequest` in OTLP's JSON into its protobuf
//! message, field by field from the tables below (field numbers as in opentelemetry-proto 1.x's
//! `logs.proto`, `metrics.proto`, `common.proto` and `resource.proto`). The workspace has no
//! protobuf runtime (search-es reads OTLP with a reader of its own, `otlp/wire.rs`), and these
//! messages need varints, fixed 64-bit fields and lengths only; the tests decode what's written
//! with the official definitions (the `opentelemetry-proto` crate, a dev-dependency).
//!
//! - **Nothing is dropped quietly.** A JSON field with no row in the tables is an error naming
//!   it (never a value), so a field added to the JSON path fails its batch, and the tests, until
//!   it has a row.
//! - **The bytes are canonical**: fields in field-number order, a scalar at its default left out
//!   (one in a oneof or `optional` is written whatever it is), repeated numbers packed. That is
//!   what a generated encoder writes, and the tests compare with one.
//! - **A value its field can't hold is an error**, never a wrapped or truncated one: an
//!   `intValue` past int64 (`crate::any_value` sends such an integer as its digits in a
//!   `stringValue`, in both encodings), a negative `uint32`, two members of one oneof.
//! - A collector answers a protobuf request in protobuf: [`partial`] and [`status_message`] read
//!   `Export*ServiceResponse.partial_success` and `google.rpc.Status.message`. Nothing is sized
//!   from a length an answer states: a field is a slice of the bytes present.

use crate::Signal;
use serde_json::Value;

#[derive(Clone, Copy)]
enum Kind {
    Str,
    /// `fixed64`: in JSON a string of digits, or a number.
    Fixed64,
    /// `sfixed64`.
    SFixed64,
    Double,
    Bool,
    /// An enum or `int32`: a varint.
    Int32,
    /// `uint32`: a varint, never negative.
    UInt32,
    Msg(&'static Message),
    /// `repeated` messages.
    Msgs(&'static Message),
    /// `repeated fixed64`, packed.
    Fixed64s,
    /// `repeated double`, packed.
    Doubles,
    /// `AnyValue`.
    Any,
}

struct Field {
    /// Its name in OTLP's JSON.
    name: &'static str,
    number: u32,
    kind: Kind,
    presence: Presence,
}

#[derive(Clone, Copy, PartialEq)]
enum Presence {
    /// Left out at its default.
    Plain,
    /// `optional`: written whatever it is.
    Optional,
    /// A member of its message's oneof (none here has two): written whatever it is, and alone.
    Oneof,
}

struct Message {
    name: &'static str,
    /// In field-number order (a test checks).
    fields: &'static [Field],
}

const fn f(name: &'static str, number: u32, kind: Kind) -> Field {
    Field { name, number, kind, presence: Presence::Plain }
}

const fn opt(name: &'static str, number: u32, kind: Kind) -> Field {
    Field { name, number, kind, presence: Presence::Optional }
}

const fn one(name: &'static str, number: u32, kind: Kind) -> Field {
    Field { name, number, kind, presence: Presence::Oneof }
}

const KEY_VALUE: Message = Message { name: "KeyValue", fields: &[f("key", 1, Kind::Str), f("value", 2, Kind::Any)] };
const RESOURCE: Message = Message { name: "Resource", fields: &[f("attributes", 1, Kind::Msgs(&KEY_VALUE)), f("droppedAttributesCount", 2, Kind::UInt32)] };
const SCOPE: Message = Message { name: "InstrumentationScope", fields: &[f("name", 1, Kind::Str), f("version", 2, Kind::Str), f("attributes", 3, Kind::Msgs(&KEY_VALUE))] };

const LOG_RECORD: Message = Message {
    name: "LogRecord",
    fields: &[
        f("timeUnixNano", 1, Kind::Fixed64),
        f("severityNumber", 2, Kind::Int32),
        f("severityText", 3, Kind::Str),
        f("body", 5, Kind::Any),
        f("attributes", 6, Kind::Msgs(&KEY_VALUE)),
        f("droppedAttributesCount", 7, Kind::UInt32),
        f("observedTimeUnixNano", 11, Kind::Fixed64),
        f("eventName", 12, Kind::Str),
    ],
};
const SCOPE_LOGS: Message = Message { name: "ScopeLogs", fields: &[f("scope", 1, Kind::Msg(&SCOPE)), f("logRecords", 2, Kind::Msgs(&LOG_RECORD)), f("schemaUrl", 3, Kind::Str)] };
const RESOURCE_LOGS: Message = Message { name: "ResourceLogs", fields: &[f("resource", 1, Kind::Msg(&RESOURCE)), f("scopeLogs", 2, Kind::Msgs(&SCOPE_LOGS)), f("schemaUrl", 3, Kind::Str)] };
const LOGS: Message = Message { name: "ExportLogsServiceRequest", fields: &[f("resourceLogs", 1, Kind::Msgs(&RESOURCE_LOGS))] };

const NUMBER_POINT: Message = Message {
    name: "NumberDataPoint",
    fields: &[
        f("startTimeUnixNano", 2, Kind::Fixed64),
        f("timeUnixNano", 3, Kind::Fixed64),
        one("asDouble", 4, Kind::Double),
        one("asInt", 6, Kind::SFixed64),
        f("attributes", 7, Kind::Msgs(&KEY_VALUE)),
    ],
};
const HISTOGRAM_POINT: Message = Message {
    name: "HistogramDataPoint",
    fields: &[
        f("startTimeUnixNano", 2, Kind::Fixed64),
        f("timeUnixNano", 3, Kind::Fixed64),
        f("count", 4, Kind::Fixed64),
        opt("sum", 5, Kind::Double),
        f("bucketCounts", 6, Kind::Fixed64s),
        f("explicitBounds", 7, Kind::Doubles),
        f("attributes", 9, Kind::Msgs(&KEY_VALUE)),
        opt("min", 11, Kind::Double),
        opt("max", 12, Kind::Double),
    ],
};
const GAUGE: Message = Message { name: "Gauge", fields: &[f("dataPoints", 1, Kind::Msgs(&NUMBER_POINT))] };
const SUM: Message = Message { name: "Sum", fields: &[f("dataPoints", 1, Kind::Msgs(&NUMBER_POINT)), f("aggregationTemporality", 2, Kind::Int32), f("isMonotonic", 3, Kind::Bool)] };
const HISTOGRAM: Message = Message { name: "Histogram", fields: &[f("dataPoints", 1, Kind::Msgs(&HISTOGRAM_POINT)), f("aggregationTemporality", 2, Kind::Int32)] };
const METRIC: Message = Message {
    name: "Metric",
    fields: &[f("name", 1, Kind::Str), f("description", 2, Kind::Str), f("unit", 3, Kind::Str), one("gauge", 5, Kind::Msg(&GAUGE)), one("sum", 7, Kind::Msg(&SUM)), one("histogram", 9, Kind::Msg(&HISTOGRAM))],
};
const SCOPE_METRICS: Message = Message { name: "ScopeMetrics", fields: &[f("scope", 1, Kind::Msg(&SCOPE)), f("metrics", 2, Kind::Msgs(&METRIC)), f("schemaUrl", 3, Kind::Str)] };
const RESOURCE_METRICS: Message = Message { name: "ResourceMetrics", fields: &[f("resource", 1, Kind::Msg(&RESOURCE)), f("scopeMetrics", 2, Kind::Msgs(&SCOPE_METRICS)), f("schemaUrl", 3, Kind::Str)] };
const METRICS: Message = Message { name: "ExportMetricsServiceRequest", fields: &[f("resourceMetrics", 1, Kind::Msgs(&RESOURCE_METRICS))] };

/// `body` (`signal`'s export request in OTLP's JSON) as its protobuf message. `Err` names a
/// field the tables don't have, or one whose value isn't its type's, never a value.
pub fn encode(signal: Signal, body: &Value) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    message(&mut out, if signal == Signal::Logs { &LOGS } else { &METRICS }, body)?;
    Ok(out)
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A field's key: its number and wire type (0 a varint, 1 eight bytes, 2 length-delimited).
fn key(out: &mut Vec<u8>, number: u32, wire: u8) {
    varint(out, (u64::from(number) << 3) | u64::from(wire));
}

fn delimited(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    key(out, number, 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn fixed64(out: &mut Vec<u8>, number: u32, bytes: [u8; 8]) {
    key(out, number, 1);
    out.extend_from_slice(&bytes);
}

/// A 64-bit integer as protobuf's JSON has it: a string of digits, or a number.
fn int<T: std::str::FromStr + TryFrom<i64> + TryFrom<u64>>(v: &Value) -> Option<T> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_i64().and_then(|i| T::try_from(i).ok()).or_else(|| n.as_u64().and_then(|u| T::try_from(u).ok())),
        _ => None,
    }
}

/// A double as protobuf's JSON has it: a number, or `"NaN"`, `"Infinity"` or `"-Infinity"`.
fn double(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => None,
        },
        _ => None,
    }
}

/// A JSON field's name as an error shows it (it's roll's own, but cut all the same).
fn shown(name: &str) -> String {
    name.chars().take(48).collect()
}

fn message(out: &mut Vec<u8>, m: &'static Message, v: &Value) -> Result<(), String> {
    let Some(o) = v.as_object() else { return Err(format!("OTLP's {} isn't an object", m.name)) };
    if let Some(k) = o.keys().find(|k| !m.fields.iter().any(|f| f.name == *k)) {
        return Err(format!("OTLP's {}.{} has no protobuf field here", m.name, shown(k)));
    }
    // A null is a field left out, as in protobuf's JSON.
    let given = |field: &Field| o.get(field.name).filter(|x| !x.is_null());
    let mut members = m.fields.iter().filter(|f| f.presence == Presence::Oneof && given(f).is_some());
    if let (Some(a), Some(b)) = (members.next(), members.next()) {
        return Err(format!("OTLP's {} holds both {} and {} (a oneof takes one)", m.name, a.name, b.name));
    }
    for field in m.fields {
        let Some(x) = given(field) else { continue };
        let bad = || format!("OTLP's {}.{} isn't its type's", m.name, field.name);
        let n = field.number;
        let always = field.presence != Presence::Plain;
        match field.kind {
            Kind::Str => {
                let s = x.as_str().ok_or_else(bad)?;
                if always || !s.is_empty() {
                    delimited(out, n, s.as_bytes());
                }
            }
            Kind::Fixed64 => {
                let u: u64 = int(x).ok_or_else(bad)?;
                if always || u != 0 {
                    fixed64(out, n, u.to_le_bytes());
                }
            }
            Kind::SFixed64 => {
                let i: i64 = int(x).ok_or_else(bad)?;
                if always || i != 0 {
                    fixed64(out, n, i.to_le_bytes());
                }
            }
            Kind::Double => {
                let d = double(x).ok_or_else(bad)?;
                if always || d != 0.0 {
                    fixed64(out, n, d.to_le_bytes());
                }
            }
            Kind::Bool => {
                let b = x.as_bool().ok_or_else(bad)?;
                if always || b {
                    key(out, n, 0);
                    out.push(u8::from(b));
                }
            }
            Kind::Int32 => {
                let i: i32 = int(x).ok_or_else(bad)?;
                if always || i != 0 {
                    key(out, n, 0);
                    // A negative one is sign-extended to ten bytes, as protobuf's int32 is.
                    varint(out, i64::from(i) as u64);
                }
            }
            Kind::UInt32 => {
                let u: u32 = int(x).ok_or_else(bad)?;
                if always || u != 0 {
                    key(out, n, 0);
                    varint(out, u64::from(u));
                }
            }
            Kind::Msg(inner) => {
                let mut body = Vec::new();
                message(&mut body, inner, x)?;
                delimited(out, n, &body);
            }
            Kind::Msgs(inner) => {
                let mut body = Vec::new();
                for item in x.as_array().ok_or_else(bad)? {
                    body.clear();
                    message(&mut body, inner, item)?;
                    delimited(out, n, &body);
                }
            }
            Kind::Fixed64s | Kind::Doubles => {
                let list = x.as_array().ok_or_else(bad)?;
                if !list.is_empty() {
                    key(out, n, 2);
                    varint(out, list.len() as u64 * 8);
                    for item in list {
                        let bytes = if matches!(field.kind, Kind::Doubles) { double(item).map(f64::to_le_bytes) } else { int::<u64>(item).map(u64::to_le_bytes) };
                        out.extend_from_slice(&bytes.ok_or_else(bad)?);
                    }
                }
            }
            Kind::Any => {
                let mut body = Vec::new();
                any_value(&mut body, x)?;
                delimited(out, n, &body);
            }
        }
    }
    Ok(())
}

/// An `AnyValue`: the one value it holds, written whatever it is (a oneof). Lists, maps and
/// bytes have no row: `crate::any_value` sends objects and lists as their JSON text.
fn any_value(out: &mut Vec<u8>, v: &Value) -> Result<(), String> {
    let Some(o) = v.as_object() else { return Err("OTLP's AnyValue isn't an object".into()) };
    let mut set = o.iter().filter(|(_, x)| !x.is_null());
    let Some((name, x)) = set.next() else { return Ok(()) };
    if set.next().is_some() {
        return Err("OTLP's AnyValue holds more than one value".into());
    }
    let bad = || format!("OTLP's AnyValue.{} isn't its type's", shown(name));
    match name.as_str() {
        "stringValue" => delimited(out, 1, x.as_str().ok_or_else(bad)?.as_bytes()),
        "boolValue" => {
            key(out, 2, 0);
            out.push(u8::from(x.as_bool().ok_or_else(bad)?));
        }
        "intValue" => {
            key(out, 3, 0);
            varint(out, int::<i64>(x).ok_or_else(bad)? as u64);
        }
        "doubleValue" => fixed64(out, 4, double(x).ok_or_else(bad)?.to_le_bytes()),
        _ => return Err(format!("OTLP's AnyValue.{} has no protobuf field here", shown(name))),
    }
    Ok(())
}

/// A field's value, as far as answers need it.
enum Wire<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    /// A fixed 32 or 64 bit field: read past.
    Fixed,
}

fn read_varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..10 {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        if i == 9 && byte > 1 {
            return None;
        }
        v |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(head)
}

/// A message's fields in order; `None` when it isn't one (a length past the bytes present, a
/// group, field 0).
fn fields(mut b: &[u8]) -> Option<Vec<(u64, Wire<'_>)>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let k = read_varint(&mut b)?;
        let value = match k & 7 {
            0 => Wire::Varint(read_varint(&mut b)?),
            1 => take(&mut b, 8).map(|_| Wire::Fixed)?,
            2 => {
                let n = usize::try_from(read_varint(&mut b)?).ok()?;
                Wire::Bytes(take(&mut b, n)?)
            }
            5 => take(&mut b, 4).map(|_| Wire::Fixed)?,
            _ => return None,
        };
        if k >> 3 == 0 {
            return None;
        }
        out.push((k >> 3, value));
    }
    Some(out)
}

/// A string field of `fields` (the last one given, as protobuf reads a field given twice).
fn string(fields: &[(u64, Wire<'_>)], number: u64) -> Option<String> {
    fields.iter().rev().find_map(|(n, w)| match w {
        Wire::Bytes(b) if *n == number => std::str::from_utf8(b).ok().map(str::to_string),
        _ => None,
    })
}

/// How many records an `ExportLogsServiceResponse` or `ExportMetricsServiceResponse` says the
/// collector rejected (`partial_success`: field 1, its count field 1 and its words field 2 in
/// both), and its words; 0 for an empty or other answer.
pub(crate) fn partial(answer: &[u8]) -> (i64, Option<String>) {
    let inner = fields(answer).and_then(|top| {
        top.iter().rev().find_map(|(n, w)| match w {
            Wire::Bytes(b) if *n == 1 => fields(b),
            _ => None,
        })
    });
    let Some(p) = inner else { return (0, None) };
    let rejected = p.iter().rev().find_map(|(n, w)| match w {
        Wire::Varint(v) if *n == 1 => Some(*v as i64),
        _ => None,
    });
    (rejected.unwrap_or(0), string(&p, 2).filter(|m| !m.is_empty()))
}

/// A failed batch's `google.rpc.Status.message` (field 2): `None` when the body isn't a protobuf
/// message at all, `Some(None)` for one that has no words.
pub(crate) fn status_message(body: &[u8]) -> Option<Option<String>> {
    Some(string(&fields(body)?, 2).filter(|m| !m.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as Any;
    use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point::Value as Number};
    use prost::Message as _;
    use serde_json::json;

    fn all() -> Vec<&'static Message> {
        vec![&KEY_VALUE, &RESOURCE, &SCOPE, &LOG_RECORD, &SCOPE_LOGS, &RESOURCE_LOGS, &LOGS, &NUMBER_POINT, &HISTOGRAM_POINT, &GAUGE, &SUM, &HISTOGRAM, &METRIC, &SCOPE_METRICS, &RESOURCE_METRICS, &METRICS]
    }

    /// A logs request in OTLP's JSON, as the exports build one, decodes with the official
    /// definitions to the same records, and is byte for byte what their encoder writes.
    #[test]
    fn logs_decode_with_the_official_definitions() {
        let body = json!({ "resourceLogs": [{
            "resource": { "attributes": [crate::attribute("service.name", &json!("roll-search")), crate::attribute("roll.search.cluster", &json!("logs"))] },
            "scopeLogs": [{ "scope": { "name": "roll.search.slowlog" }, "logRecords": [
                { "timeUnixNano": crate::nanos(1_765_000_000_123), "severityNumber": 13, "severityText": "WARN", "body": { "stringValue": "[logs][0] took 9ms" }, "attributes": [
                    crate::attribute("elasticsearch.slowlog.took_millis", &json!(9)),
                    crate::attribute("negative", &json!(-3)),
                    crate::attribute("ratio", &json!(0.25)),
                    crate::attribute("cached", &json!(false)),
                    crate::attribute("empty", &json!("")),
                    crate::attribute("source", &json!({ "query": { "match_all": {} } })),
                    crate::attribute("unsigned", &json!(u64::MAX)),
                    crate::attribute("ünïcode", &json!("naïve ☃")),
                ] },
                { "timeUnixNano": "0", "severityNumber": 9, "severityText": "INFO", "body": { "stringValue": "" }, "attributes": [] },
            ] }],
        }] });
        let bytes = encode(Signal::Logs, &body).unwrap();
        let got = ExportLogsServiceRequest::decode(bytes.as_slice()).unwrap();
        assert_eq!(got.encode_to_vec(), bytes, "canonical: as the generated encoder writes it");
        // What bounds a log batch: its protobuf is never over its JSON.
        assert!(bytes.len() < serde_json::to_vec(&body).unwrap().len());
        // The official reading of the same JSON is the same message.
        assert_eq!(got, serde_json::from_value::<ExportLogsServiceRequest>(body.clone()).unwrap());

        let resource = got.resource_logs[0].resource.as_ref().unwrap();
        assert_eq!(resource.attributes.iter().map(|a| (a.key.as_str(), a.value.as_ref().unwrap().value.clone().unwrap())).collect::<Vec<_>>(), [("service.name", Any::StringValue("roll-search".into())), ("roll.search.cluster", Any::StringValue("logs".into()))]);
        let scope = &got.resource_logs[0].scope_logs[0];
        assert_eq!(scope.scope.as_ref().unwrap().name, "roll.search.slowlog");
        let r = &scope.log_records[0];
        assert_eq!((r.time_unix_nano, r.severity_number, r.severity_text.as_str()), (1_765_000_000_123_000_000, 13, "WARN"));
        assert_eq!(r.body.as_ref().unwrap().value, Some(Any::StringValue("[logs][0] took 9ms".into())));
        let attrs: Vec<(&str, Any)> = r.attributes.iter().map(|a| (a.key.as_str(), a.value.as_ref().unwrap().value.clone().unwrap())).collect();
        assert_eq!(
            attrs,
            [
                ("elasticsearch.slowlog.took_millis", Any::IntValue(9)),
                ("negative", Any::IntValue(-3)),
                ("ratio", Any::DoubleValue(0.25)),
                ("cached", Any::BoolValue(false)),
                ("empty", Any::StringValue(String::new())),
                ("source", Any::StringValue(r#"{"query":{"match_all":{}}}"#.into())),
                // Past int64: its digits, as `crate::any_value` writes them for both encodings.
                ("unsigned", Any::StringValue(u64::MAX.to_string())),
                ("ünïcode", Any::StringValue("naïve ☃".into())),
            ]
        );
        // Defaults are left out of a message, and a oneof's value is kept whatever it is.
        let quiet = &scope.log_records[1];
        assert_eq!((quiet.time_unix_nano, quiet.severity_number, quiet.attributes.len()), (0, 9, 0));
        assert_eq!(quiet.body.as_ref().unwrap().value, Some(Any::StringValue(String::new())));
    }

    #[test]
    fn metrics_decode_with_the_official_definitions() {
        let (start, end) = (crate::nanos(1_765_000_000_000), crate::nanos(1_765_000_060_000));
        let body = json!({ "resourceMetrics": [{ "resource": { "attributes": [crate::attribute("service.name", &json!("roll-search"))] }, "scopeMetrics": [{ "scope": { "name": "roll.search.metrics" }, "metrics": [
            { "name": "roll.search.requests", "description": "Requests the cluster answered, by kind and outcome.", "unit": "{request}",
              "sum": { "dataPoints": [{ "startTimeUnixNano": start, "timeUnixNano": end, "asInt": "42", "attributes": [crate::attribute("kind", &json!("search")), crate::attribute("outcome", &json!("ok"))] }], "aggregationTemporality": 1, "isMonotonic": true } },
            { "name": "roll.search.request.duration", "description": "Latency of the requests that ran, by kind.", "unit": "s",
              "histogram": { "dataPoints": [{ "startTimeUnixNano": start, "timeUnixNano": end, "count": "7", "bucketCounts": ["0", "3", "4"], "explicitBounds": [0.001, 0.0025], "attributes": [crate::attribute("kind", &json!("search"))] }], "aggregationTemporality": 1 } },
            { "name": "roll.search.export.test", "description": "A test the export's admin asked for.", "unit": "1",
              "gauge": { "dataPoints": [{ "timeUnixNano": end, "asInt": "0" }] } },
            // No points in a minute's batch: the metric still names its kind.
            { "name": "empty", "sum": { "dataPoints": [], "aggregationTemporality": 1, "isMonotonic": true } },
        ] }] }] });
        let bytes = encode(Signal::Metrics, &body).unwrap();
        let got = ExportMetricsServiceRequest::decode(bytes.as_slice()).unwrap();
        assert_eq!(got.encode_to_vec(), bytes, "canonical: as the generated encoder writes it");
        // The official reading of the same JSON is the same message.
        assert_eq!(got, serde_json::from_value::<ExportMetricsServiceRequest>(body.clone()).unwrap());

        let metrics = &got.resource_metrics[0].scope_metrics[0].metrics;
        assert_eq!(got.resource_metrics[0].scope_metrics[0].scope.as_ref().unwrap().name, "roll.search.metrics");
        assert_eq!((metrics[0].name.as_str(), metrics[0].unit.as_str()), ("roll.search.requests", "{request}"));
        let Some(Data::Sum(sum)) = &metrics[0].data else { panic!("a sum: {:?}", metrics[0]) };
        assert_eq!((sum.aggregation_temporality, sum.is_monotonic), (1, true), "delta, monotonic");
        let p = &sum.data_points[0];
        assert_eq!((p.start_time_unix_nano, p.time_unix_nano, p.value), (1_765_000_000_000_000_000, 1_765_000_060_000_000_000, Some(Number::AsInt(42))));
        assert_eq!(p.attributes.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["kind", "outcome"]);
        let Some(Data::Histogram(h)) = &metrics[1].data else { panic!("a histogram: {:?}", metrics[1]) };
        let p = &h.data_points[0];
        assert_eq!((h.aggregation_temporality, p.count, p.sum, p.bucket_counts.as_slice(), p.explicit_bounds.as_slice()), (1, 7, None, &[0, 3, 4][..], &[0.001, 0.0025][..]));
        let Some(Data::Gauge(g)) = &metrics[2].data else { panic!("a gauge: {:?}", metrics[2]) };
        assert_eq!((g.data_points[0].start_time_unix_nano, g.data_points[0].value), (0, Some(Number::AsInt(0))), "a oneof's zero is kept");
        assert!(matches!(&metrics[3].data, Some(Data::Sum(s)) if s.data_points.is_empty() && s.is_monotonic));
    }

    /// What the tables don't have, and a value its field can't hold, fail, naming the field and
    /// never a value; the tables are in field-number order, which is what makes the bytes
    /// canonical.
    #[test]
    fn an_unknown_field_is_refused_by_name() {
        let record = |extra: Value| json!({ "resourceLogs": [{ "scopeLogs": [{ "logRecords": [extra] }] }] });
        let metric = |extra: Value| json!({ "resourceMetrics": [{ "scopeMetrics": [{ "metrics": [extra] }] }] });
        for (signal, body, why) in [
            (Signal::Logs, record(json!({ "traceId": "secret-value-0123" })), "LogRecord.traceId has no protobuf field"),
            (Signal::Logs, record(json!({ "body": { "kvlistValue": { "values": [] } } })), "AnyValue.kvlistValue has no protobuf field"),
            (Signal::Logs, record(json!({ "body": { "stringValue": "a", "intValue": "secret-value-0123" } })), "more than one value"),
            (Signal::Logs, record(json!({ "timeUnixNano": "secret-value-0123" })), "LogRecord.timeUnixNano isn't its type's"),
            (Signal::Logs, record(json!({ "attributes": [{ "key": "k", "value": { "intValue": "-secret-value-0123" } }] })), "AnyValue.intValue isn't its type's"),
            // Past int64, and a negative uint32: refused, never wrapped.
            (Signal::Logs, record(json!({ "body": { "intValue": u64::MAX.to_string() } })), "AnyValue.intValue isn't its type's"),
            (Signal::Logs, record(json!({ "droppedAttributesCount": -1 })), "LogRecord.droppedAttributesCount isn't its type's"),
            (Signal::Logs, json!({ "resourceLogs": {} }), "ExportLogsServiceRequest.resourceLogs isn't its type's"),
            (Signal::Logs, json!({ "resourceMetrics": [] }), "ExportLogsServiceRequest.resourceMetrics has no protobuf field"),
            // A oneof takes one member: a decoder would keep the last and drop the other.
            (Signal::Metrics, metric(json!({ "name": "m", "gauge": { "dataPoints": [] }, "sum": { "dataPoints": [] } })), "Metric holds both gauge and sum"),
            (Signal::Metrics, metric(json!({ "name": "m", "gauge": { "dataPoints": [{ "asDouble": 1.5, "asInt": "2" }] } })), "NumberDataPoint holds both asDouble and asInt"),
        ] {
            let e = encode(signal, &body).unwrap_err();
            assert!(e.contains(why) && !e.contains("secret-value"), "{e}");
        }
        // A uint32 in its range is a varint, and a null member of a oneof is one left out.
        assert_eq!(encode(Signal::Logs, &record(json!({ "droppedAttributesCount": 300 }))).unwrap(), [0x0a, 0x07, 0x12, 0x05, 0x12, 0x03, 0x38, 0xac, 0x02]);
        assert!(encode(Signal::Metrics, &metric(json!({ "name": "m", "gauge": null, "sum": { "dataPoints": [] } }))).is_ok());
        for m in all() {
            assert!(m.fields.windows(2).all(|w| w[0].number < w[1].number), "{} is in field-number order", m.name);
        }
        // An empty request is an empty message.
        assert_eq!(encode(Signal::Metrics, &json!({})).unwrap(), Vec::<u8>::new());
    }

    /// A collector's protobuf answers: a batch taken in part, and a refusal's own words.
    #[test]
    fn protobuf_answers_are_read() {
        use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceResponse};
        use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceResponse};
        let logs = ExportLogsServiceResponse { partial_success: Some(ExportLogsPartialSuccess { rejected_log_records: 2, error_message: "too old".into() }) };
        assert_eq!(partial(&logs.encode_to_vec()), (2, Some("too old".into())));
        let metrics = ExportMetricsServiceResponse { partial_success: Some(ExportMetricsPartialSuccess { rejected_data_points: 300, error_message: String::new() }) };
        assert_eq!(partial(&metrics.encode_to_vec()), (300, None));
        assert_eq!(partial(&ExportLogsServiceResponse { partial_success: None }.encode_to_vec()), (0, None));
        // `google.rpc.Status{code: 3, message, details: [Any]}`, as a collector writes it.
        let mut status = vec![0x08, 0x03];
        delimited(&mut status, 2, "slow down".as_bytes());
        delimited(&mut status, 3, &[0x0a, 0x01, b't']);
        assert_eq!(status_message(&status), Some(Some("slow down".into())));
        // A status with no words (its code alone), or with words that aren't text.
        for wordless in [&[0x08, 0x10][..], &[0x12, 0x02, 0xff, 0xfe]] {
            assert_eq!((status_message(wordless), partial(wordless)), (Some(None), (0, None)), "{wordless:?}");
        }
        // Not a message: a length past the bytes present, a group, plain words.
        for bad in [&[0x12, 0xff, 0xff, 0x03, b'x'][..], &[0x0b], b"Forbidden"] {
            assert_eq!((status_message(bad), partial(bad)), (None, (0, None)), "{bad:?}");
        }
    }
}
