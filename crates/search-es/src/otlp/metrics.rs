//! OTLP metrics (`ExportMetricsServiceRequest`, protobuf or JSON) as Elasticsearch 9.5.5's own
//! `POST /_otlp/v1/metrics` writes them, for the built-in `metrics-otel@template` (a time series
//! data stream whose `metrics-otel@mappings` holds the dynamic templates named below). What it
//! writes was observed from 9.5.5 (`fixtures/es955-metrics.*`, checked by this module's tests),
//! never read from its source.
//!
//! One document per data stream, resource, scope, attributes, `@timestamp`, `start_timestamp`,
//! `unit` and `temporality`, across the whole request (blocks of the same resource and scope
//! share documents), holding each of those data points' values under `metrics.<name>`:
//! `@timestamp` and `start_timestamp` (epoch milliseconds; no start when the point has none),
//! `unit`, `temporality` (`delta` or `cumulative`, on sums and histograms), `data_stream.*`,
//! `attributes` (always, a key-value list as an object), `resource.*` and `scope.*` (no
//! `dropped_attributes_count` when it's 0), `metrics.*`, `_doc_count` (with that mapping hint)
//! and `_metric_names_hash`. Each `create` line names each value's dynamic template
//! (`dynamic_templates`) and its unit (`dynamic_template_params`, the templates' `{{unit}}`):
//!
//! - gauge: `gauge_double` or `gauge_long`; a NaN or infinity is written as `"NaN"`,
//!   `"Infinity"` or `"-Infinity"` (the field ignores it, as Elasticsearch's does);
//! - sum: `counter_double` or `counter_long` when monotonic (any temporality), else `gauge_*`;
//! - exponential histogram: `exponential_histogram`, its own buckets (`scale`, `zero`,
//!   `positive`/`negative` `indices` and `counts`, `sum`, `min`, `max`);
//! - histogram: `exponential_histogram` at scale 38, each non-empty bucket at its centroid (the
//!   first at half its upper bound when that's positive, the overflow bucket at the last bound;
//!   no bounds: one bucket at `sum / count`, or 0 when cumulative), a delta histogram's `min`
//!   and `max` as buckets of their own;
//! - either histogram with the `aggregate_metric_double` hint, and a summary: `summary`,
//!   `{sum, value_count}` (quantiles aren't kept).
//!
//! Routing: a point's `elasticsearch.index`, else its scope's, names the index outright (the
//! document then has no `data_stream`); otherwise `metrics-<dataset>.otel-<namespace>` from the
//! point's `data_stream.*` attributes, else its scope's (a resource's are dropped, not used),
//! else the scope's name (a Collector's own telemetry to `collectortelemetry`, an
//! `encoding.format` scope attribute to that, `…/receiver/hostmetricsreceiver/…` to its
//! receiver), else `generic` and `default`. The routing attributes and
//! `elasticsearch.mapping.hints` are left out of `attributes` ([`super::logs::dimensions`]).
//!
//! Memory: each data point's values, the document it joins or starts (a fixed [`GROUP_COST`]
//! and its strings) and both copies of its metric's name are charged before they're built
//! ([`super::logs::Budget`]; at most [`super::logs::MAX_VALUES`] values a point, buckets
//! included), and held ([`super::logs::Budget::keep`]) until the request's documents are
//! written; a document's identity is hashed as it's read, never written out. Metric names and
//! units are cut at [`MAX_NAME_BYTES`] (counted with the answer's cut values).
//!
//! Rejected points are counted in `rejectedDataPoints` and named in the answer's message as
//! Elasticsearch words it (`Ignored N data points due to the following reasons: …`): a number
//! without a value, a duplicate metric name in one document, a histogram whose buckets don't
//! fit its bounds. Where 9.5.5 drops a point without counting it (no timestamp, no metric name,
//! a key-value list inside an array attribute), and for an exponential histogram's scale
//! outside -11..38 (which it writes for the field to ignore), the point is rejected and counted
//! here. `_metric_names_hash` has Elasticsearch's form (32 bits, unpadded hex) but not its
//! values, which aren't reproduced. Elasticsearch takes protobuf only (JSON is a 406); this
//! intake takes OTLP/JSON too.

use super::logs::{
    Batch, Budget, Context, Fail, Rejected, Rendered, Step, VALUE_COST, add_attribute, attributes_json, context_json_in, context_or, context_pb, dataset_base,
    dimensions, get, key_value_pb, push_line, render_as, target_from, text, uint_json,
};
use super::wire::{Fields, Wire, varint};
use crate::json::{Map, Value};
use crate::obj;
use std::collections::HashMap;

/// A metric name's or unit's longest (they're field names, a keyword dimension and `meta`
/// values); longer ones are cut and counted.
pub const MAX_NAME_BYTES: usize = 1024;
/// What a new document being built costs beyond its strings: the [`Group`] in its list (which
/// doubles as it grows), its two maps' first tables and its slot in the key index.
pub const GROUP_COST: usize = 2 * std::mem::size_of::<Group>() + 2 * (8 * VALUE_COST) + std::mem::size_of::<(u128, usize)>() + 64;
/// The scale explicit-bucket histograms are written at as exponential ones.
const MAX_SCALE: i32 = 38;
/// The scales an `exponential_histogram` field takes.
const SCALES: std::ops::RangeInclusive<i64> = -11..=38;

/// A Collector's own telemetry scopes, routed to `collectortelemetry`.
const SELF_TELEMETRY: [&str; 5] = [
    "go.opentelemetry.io/collector/receiver/receiverhelper",
    "go.opentelemetry.io/collector/scraper/scraperhelper",
    "go.opentelemetry.io/collector/processor/processorhelper",
    "go.opentelemetry.io/collector/exporter/exporterhelper",
    "go.opentelemetry.io/collector/service",
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Gauge,
    Sum,
    Histogram,
    Exponential,
    Summary,
}

/// `AggregationTemporality`.
const DELTA: u64 = 1;
const CUMULATIVE: u64 = 2;

/// What a metric gives each of its points.
struct Metric {
    name: Option<String>,
    unit: String,
    shape: Shape,
    temporality: u64,
    monotonic: bool,
}

impl Metric {
    /// A sum's or a histogram's temporality, as its documents carry it.
    fn temporality(&self) -> Option<&'static str> {
        match (self.shape, self.temporality) {
            (Shape::Gauge | Shape::Summary, _) => None,
            (_, DELTA) => Some("delta"),
            (_, CUMULATIVE) => Some("cumulative"),
            _ => None,
        }
    }
}

/// A data point as decoded, before its value is made.
#[derive(Debug, Default)]
struct Raw {
    time: u64,
    start: u64,
    attributes: Map,
    dropped: u64,
    double: Option<f64>,
    int: Option<i64>,
    count: u64,
    sum: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
    zero_threshold: f64,
    buckets: Vec<u64>,
    bounds: Vec<f64>,
    scale: i64,
    zero: u64,
    positive: (i64, Vec<u64>),
    negative: (i64, Vec<u64>),
}

/// One document being built.
struct Group {
    index: String,
    /// `(dataset, namespace)`; none for an index named outright.
    stream: Option<(String, String)>,
    time: u64,
    start: u64,
    unit: String,
    temporality: Option<&'static str>,
    attributes: Map,
    metrics: Map,
    templates: Map,
    doc_count: Option<u64>,
    /// Its resource and scope in [`Groups::contexts`].
    resource: usize,
    scope: usize,
}

/// A block's resource or scope as rendered, with its identity (its JSON and its routing): held
/// for the block's own points, and copied into [`Groups::contexts`] only when one of them starts
/// a document.
struct Ctx {
    rendered: Rendered,
    id: u128,
}

/// What a context held for the request's documents costs beyond its JSON: its slot (in a list
/// that doubles) and its place in the index of held contexts.
pub const CONTEXT_COST: usize = 2 * std::mem::size_of::<Rendered>() + std::mem::size_of::<(u128, usize)>() + 32;

use super::logs::MAX_INDEX_BYTES;

/// This process's seed for the identities documents and contexts are grouped by, so a
/// collision can't be worked out ahead of a request.
fn seed() -> u64 {
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SEED.get_or_init(|| {
        use std::hash::BuildHasher;
        std::collections::hash_map::RandomState::new().hash_one(0x6f746c70u32)
    })
}

/// A request's documents, in the order their first points came: one per data stream, resource,
/// scope, timestamp, start, unit, temporality and attributes, across the whole request (two
/// blocks of the same resource and scope share their documents, as Elasticsearch's do).
#[derive(Default)]
struct Groups {
    list: Vec<Group>,
    /// A document's identity (hashed as it's read, never written out) to its place in `list`.
    by_key: HashMap<u128, usize>,
    /// The resources and scopes the documents splice in, each once (by identity), charged
    /// ([`CONTEXT_COST`] and its JSON) until the documents are written.
    contexts: Vec<Rendered>,
    held: HashMap<u128, usize>,
}

impl Groups {
    /// A context's place in `contexts`, held (and charged) on its first use.
    fn hold(&mut self, budget: &mut Budget, c: &Ctx) -> Result<usize, Fail> {
        if let Some(&i) = self.held.get(&c.id) {
            return Ok(i);
        }
        // Only its JSON is spliced into documents: only that is held.
        budget.text(CONTEXT_COST + c.rendered.json.len())?;
        self.contexts.push(Rendered { json: c.rendered.json.clone(), ..Rendered::default() });
        self.held.insert(c.id, self.contexts.len() - 1);
        Ok(self.contexts.len() - 1)
    }
}

/// Where a block's points go: its resource and scope (or why every point of theirs is
/// rejected) and its scope's routing.
struct At<'a> {
    resource: &'a Result<Ctx, String>,
    scope: &'a Result<Ctx, String>,
    route: Option<String>,
}

const NAMELESS: &str = "a metric without a name";

/// A metric name or unit, cut at [`MAX_NAME_BYTES`] on a character boundary (counted), charged.
fn name_text(s: &str, budget: &mut Budget, batch: &mut Batch) -> Result<String, Fail> {
    let mut end = s.len().min(MAX_NAME_BYTES);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    if end < s.len() {
        batch.truncated += 1;
    }
    text(&s[..end], budget, batch)
}

fn clamp(n: u64) -> i64 {
    n.min(i64::MAX as u64) as i64
}

/// The exporter's scope routing: a dataset (made valid) for a scope without one of its own.
fn scope_route(c: &Context) -> Option<String> {
    let name = c.name.as_deref().unwrap_or_default();
    let raw = if SELF_TELEMETRY.contains(&name) {
        Some("collectortelemetry".to_string())
    } else if let Some(f) = c.attributes.get("encoding.format").and_then(Value::as_str).filter(|f| !f.is_empty()) {
        Some(f.to_string())
    } else {
        component(name, "/receiver/", "receiver").or_else(|| component(name, "/connector/", "connector"))
    };
    raw.map(|r| dataset_base(&r)).filter(|d| !d.is_empty())
}

/// `/receiver/(\w+receiver)` (or a connector's), leftmost and greedy as the exporter's regex.
fn component(name: &str, marker: &str, suffix: &str) -> Option<String> {
    let mut from = 0;
    while let Some(at) = name[from..].find(marker) {
        let rest = &name[from + at + marker.len()..];
        let run = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len())];
        if let Some(end) = (suffix.len() + 1..=run.len()).rev().find(|&e| run[..e].ends_with(suffix)) {
            return Some(run[..end].to_string());
        }
        from += at + 1;
    }
    None
}

/// The exporter's centroid of explicit bucket `i` (`bounds` non-empty, `i <= bounds.len()`).
fn centroid(bounds: &[f64], i: usize) -> f64 {
    if i == 0 {
        let v = bounds[0];
        if v > 0.0 { v / 2.0 } else { v }
    } else if i >= bounds.len() {
        bounds[i - 1]
    } else {
        bounds[i - 1] + (bounds[i] - bounds[i - 1]) / 2.0
    }
}

/// The exporter's `computeIndex`: the bucket holding `value` at `scale`.
fn compute_index(value: f64, scale: i32) -> i64 {
    let log2e = 1.0 / 2f64.ln();
    ((value.abs().ln() * log2e) * 2f64.powi(scale)).ceil() as i64 - 1
}

/// The exporter's `bucketBuffer`: centroids into scale-38 buckets, a bucket merged with the one
/// before it when they share an index.
#[derive(Default)]
struct Buckets {
    negative: Vec<(i64, i64)>,
    positive: Vec<(i64, i64)>,
    zero: i64,
}

impl Buckets {
    fn append(&mut self, center: f64, count: i64) {
        if count == 0 {
            return;
        }
        let side = if center < 0.0 {
            &mut self.negative
        } else if center > 0.0 {
            &mut self.positive
        } else {
            self.zero = self.zero.saturating_add(count);
            return;
        };
        let index = compute_index(center, MAX_SCALE);
        match side.last_mut() {
            Some(last) if last.0 == index => last.1 = last.1.saturating_add(count),
            _ => side.push((index, count)),
        }
    }

    fn write(self, m: &mut Map) {
        if self.zero > 0 {
            m.insert("zero".into(), obj! { "count" => self.zero });
        }
        for (key, list) in [("negative", self.negative.into_iter().rev().collect::<Vec<_>>()), ("positive", self.positive)] {
            if !list.is_empty() {
                m.insert(key.into(), sides(list));
            }
        }
    }
}

/// `{indices, counts}` of non-empty buckets, in order.
fn sides(list: Vec<(i64, i64)>) -> Value {
    let (indices, counts): (Vec<Value>, Vec<Value>) = list.into_iter().map(|(i, c)| (Value::from(i), Value::from(c))).unzip();
    obj! { "indices" => Value::Arr(indices), "counts" => Value::Arr(counts) }
}

/// A double as Elasticsearch writes it: a number, or `"NaN"`, `"Infinity"`, `"-Infinity"`.
fn num(f: f64) -> Value {
    if f.is_finite() {
        Value::from(f)
    } else if f.is_nan() {
        Value::from("NaN")
    } else {
        Value::from(if f > 0.0 { "Infinity" } else { "-Infinity" })
    }
}

/// `sum`, `min` and `max`, when the point has them.
fn statistics(raw: &Raw, m: &mut Map) {
    for (k, v) in [("sum", raw.sum), ("min", raw.min), ("max", raw.max)] {
        if let Some(v) = v {
            m.insert(k.into(), num(v));
        }
    }
}

/// The `elasticsearch.mapping.hints` a point names.
fn hinted(raw: &Raw, hint: &str) -> bool {
    raw.attributes.get("elasticsearch.mapping.hints").and_then(Value::as_array).is_some_and(|h| h.iter().any(|v| v.as_str() == Some(hint)))
}

/// Whether a value holds a key-value list inside an array (Elasticsearch drops such a point).
fn list_in_array(v: &Value, in_array: bool) -> bool {
    match v {
        Value::Arr(a) => a.iter().any(|x| list_in_array(x, true)),
        Value::Obj(o) => in_array || o.values().any(|x| list_in_array(x, false)),
        _ => false,
    }
}

/// A point's value and its dynamic template, or why it's rejected.
fn value_of(raw: &Raw, m: &Metric) -> Result<(Value, &'static str), String> {
    let name = m.name.as_deref().unwrap_or_default();
    match m.shape {
        Shape::Gauge | Shape::Sum => {
            // Any monotonic sum is a counter, whatever its temporality (Elasticsearch's rule).
            let counter = m.shape == Shape::Sum && m.monotonic;
            match (raw.double, raw.int) {
                (Some(d), _) => Ok((num(d), if counter { "counter_double" } else { "gauge_double" })),
                (None, Some(i)) => Ok((Value::from(i), if counter { "counter_long" } else { "gauge_long" })),
                (None, None) => Err(format!("number data point without a value, ignoring {name}")),
            }
        }
        Shape::Summary => Ok((obj! { "sum" => num(raw.sum.unwrap_or(0.0)), "value_count" => clamp(raw.count) }, "summary")),
        Shape::Histogram | Shape::Exponential if hinted(raw, "aggregate_metric_double") => {
            Ok((obj! { "sum" => num(raw.sum.unwrap_or(0.0)), "value_count" => clamp(raw.count) }, "summary"))
        }
        Shape::Exponential if !SCALES.contains(&raw.scale) => Err(format!("exponential histogram {name} has scale {}, outside -11..38", raw.scale)),
        Shape::Exponential => {
            // `toNativeExponentialHistogram`: the point's own buckets.
            let mut out = Map::new();
            out.insert("scale".into(), Value::from(raw.scale));
            if raw.zero > 0 {
                let mut z = obj! { "count" => clamp(raw.zero) };
                if let (Value::Obj(z), true) = (&mut z, raw.zero_threshold > 0.0) {
                    z.insert("threshold".into(), num(raw.zero_threshold));
                }
                out.insert("zero".into(), z);
            }
            for (key, (offset, counts)) in [("negative", &raw.negative), ("positive", &raw.positive)] {
                let list: Vec<(i64, i64)> = counts.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, &c)| (offset + i as i64, clamp(c))).collect();
                if !list.is_empty() {
                    out.insert(key.into(), sides(list));
                }
            }
            statistics(raw, &mut out);
            Ok((Value::Obj(out), "exponential_histogram"))
        }
        Shape::Histogram => {
            // `explicitToNativeExponentialHistogram`.
            let (bc, eb) = (&raw.buckets, &raw.bounds);
            if !bc.is_empty() && bc.len() != eb.len() + 1 {
                return Err(format!("histogram {name:?} bucket count must be one greater than explicit bounds count, ignoring"));
            }
            if eb.windows(2).any(|w| w[0].partial_cmp(&w[1]) != Some(std::cmp::Ordering::Less)) {
                return Err(format!("histogram {name:?} bounds are not sorted or are not unique, ignoring"));
            }
            let cumulative = m.temporality == CUMULATIVE;
            let mut buf = Buckets::default();
            if !bc.is_empty() && !eb.is_empty() {
                let last = bc.iter().rposition(|c| *c > 0);
                let mut min_handled = false;
                for (i, &c) in bc.iter().enumerate().filter(|(_, c)| **c > 0) {
                    let (mut count, mut center, mut then_max) = (clamp(c), centroid(eb, i), None);
                    if !cumulative {
                        if let (Some(min), false) = (raw.min, min_handled) {
                            if center > min && count > 1 {
                                buf.append(min, 1);
                                count -= 1;
                            } else {
                                center = min;
                            }
                            min_handled = true;
                        }
                        if let (Some(max), true) = (raw.max, last == Some(i)) {
                            if center < max && count > 1 {
                                then_max = Some(max);
                                count -= 1;
                            } else {
                                center = max;
                            }
                        }
                    }
                    buf.append(center, count);
                    if let Some(max) = then_max {
                        buf.append(max, 1);
                    }
                }
            } else if raw.count > 0 {
                let value = match raw.sum {
                    Some(sum) if !cumulative => sum / raw.count as f64,
                    _ => 0.0,
                };
                buf.append(value, clamp(raw.count));
            } else {
                return Ok((obj! { "scale" => MAX_SCALE }, "exponential_histogram"));
            }
            let mut out = Map::new();
            out.insert("scale".into(), Value::from(MAX_SCALE));
            buf.write(&mut out);
            statistics(raw, &mut out);
            Ok((Value::Obj(out), "exponential_histogram"))
        }
    }
}

/// Values a built value holds, as charged.
fn entries(v: &Value) -> usize {
    match v {
        Value::Arr(a) => 1 + a.iter().map(entries).sum::<usize>(),
        Value::Obj(o) => 1 + o.values().map(entries).sum::<usize>(),
        _ => 1,
    }
}

/// Streams a value into a document's identity, every object's keys sorted (nothing is written
/// out).
fn identity(h: &mut xxhash_rust::xxh3::Xxh3, v: &Value) {
    let text = |h: &mut xxhash_rust::xxh3::Xxh3, s: &str| {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    match v {
        Value::Null => h.update(b"n"),
        Value::Bool(b) => h.update(if *b { b"t" } else { b"f" }),
        Value::Str(s) => {
            h.update(b"s");
            text(h, s);
        }
        Value::Arr(a) => {
            h.update(b"a");
            h.update(&(a.len() as u64).to_le_bytes());
            a.iter().for_each(|x| identity(h, x));
        }
        Value::Obj(o) => {
            h.update(b"o");
            h.update(&(o.len() as u64).to_le_bytes());
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            for k in keys {
                text(h, k);
                identity(h, &o[k.as_str()]);
            }
        }
        // A number's text is a few bytes.
        other => {
            h.update(b"#");
            text(h, &other.to_json());
        }
    }
}

/// Adds a decoded point to the request's documents; whether it was kept (else rejected).
#[allow(clippy::too_many_arguments)]
fn add(out: &mut Batch, budget: &mut Budget, groups: &mut Groups, m: &Metric, mut raw: Raw, at: &At<'_>, resource: &Ctx, scope: &Ctx) -> Result<bool, Fail> {
    let name = m.name.as_deref().unwrap_or_default();
    if raw.time == 0 {
        out.reject(format!("data point without a timestamp, ignoring {name}"));
        return Ok(false);
    }
    if raw.attributes.values().any(|v| list_in_array(v, false)) {
        out.reject(format!("data point with a key-value list inside an array attribute, ignoring {name}"));
        return Ok(false);
    }
    let (value, template) = match value_of(&raw, m) {
        Ok(v) => v,
        Err(why) => {
            out.reject(why);
            return Ok(false);
        }
    };
    // `_doc_count` takes a positive count: a histogram with none gets no field.
    let doc_count = Some(if matches!(m.shape, Shape::Gauge | Shape::Sum) { 1 } else { raw.count }).filter(|n| *n > 0 && hinted(&raw, "_doc_count"));
    // The value, its name twice (the `metrics` key and the `metrics.<name>` template key) and
    // the template's value: all held until the request's documents are written.
    let held = entries(&value) * VALUE_COST + 2 * (VALUE_COST + name.len()) + "metrics.".len() + VALUE_COST;
    budget.text(held)?;
    let sc = &scope.rendered;
    // The point's own routing attributes, else its scope's (a resource's don't route), else the
    // scope's routing, else `generic`.
    // Checked before anything is copied (a scope's too-long name was never kept).
    let own = raw.attributes.get("elasticsearch.index").and_then(Value::as_str).filter(|i| !i.is_empty());
    if own.map_or(sc.index_too_long, |i| i.len() > MAX_INDEX_BYTES) {
        out.reject(format!("elasticsearch.index longer than {MAX_INDEX_BYTES} bytes, ignoring {name}"));
        return Ok(false);
    }
    let named = own.map(str::to_string).or_else(|| sc.index.clone());
    let (index, stream) = match named {
        Some(index) => (super::logs::admit_index(out, index), None),
        None => {
            let (mut dataset, namespace) = target_from(&raw.attributes, sc, &Rendered::default());
            let explicit = raw.attributes.get("data_stream.dataset").and_then(Value::as_str).is_some_and(|d| !dataset_base(d).is_empty()) || sc.dataset.is_some();
            if let (false, Some(r)) = (explicit, &at.route) {
                dataset = format!("{r}.otel");
            }
            (super::logs::admit(out, "metrics", &dataset, &namespace), Some((dataset, namespace)))
        }
    };
    let Some(index) = index else { return Ok(false) };
    dimensions(&mut raw.attributes);
    let temporality = m.temporality();
    let mut h = xxhash_rust::xxh3::Xxh3::with_seed(seed());
    for part in [index.as_bytes(), m.unit.as_bytes(), temporality.unwrap_or_default().as_bytes()] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.update(&raw.time.to_le_bytes());
    h.update(&raw.start.to_le_bytes());
    h.update(&resource.id.to_le_bytes());
    h.update(&scope.id.to_le_bytes());
    let mut keys: Vec<&String> = raw.attributes.keys().collect();
    keys.sort();
    h.update(&(keys.len() as u64).to_le_bytes());
    for k in keys {
        identity(&mut h, &Value::from(k.as_str()));
        identity(&mut h, &raw.attributes[k.as_str()]);
    }
    let key = h.digest128();
    let at_doc = match groups.by_key.get(&key) {
        Some(&i) => {
            // Joining a document: what the point decoded (its attributes, its buckets) goes; only
            // its value and name stay held.
            if !groups.list[i].metrics.contains_key(name) {
                budget.record_done();
                budget.text(held)?;
            }
            i
        }
        None => {
            let stream_len = stream.as_ref().map_or(0, |(d, n)| d.len() + n.len());
            budget.text(GROUP_COST + index.len() + stream_len + m.unit.len())?;
            let (resource, scope) = (groups.hold(budget, resource)?, groups.hold(budget, scope)?);
            groups.list.push(Group {
                index,
                stream,
                time: raw.time,
                start: raw.start,
                unit: m.unit.clone(),
                temporality,
                attributes: std::mem::take(&mut raw.attributes),
                metrics: Map::new(),
                templates: Map::new(),
                doc_count: None,
                resource,
                scope,
            });
            groups.by_key.insert(key, groups.list.len() - 1);
            groups.list.len() - 1
        }
    };
    let g = &mut groups.list[at_doc];
    if g.metrics.contains_key(name) {
        out.reject(format!("Duplicate metric name '{name}' for timestamp {}", raw.time));
        return Ok(false);
    }
    if doc_count.is_some() {
        g.doc_count = doc_count;
    }
    g.templates.insert(format!("metrics.{name}"), Value::from(template));
    g.metrics.insert(name.to_string(), value);
    Ok(true)
}

/// Writes the request's documents, then gives back what they and their contexts held.
fn flush(out: &mut Batch, budget: &mut Budget, groups: Groups) -> Result<(), Fail> {
    for g in groups.list {
        let mut names: Vec<&String> = g.metrics.keys().collect();
        names.sort();
        let mut hasher = xxhash_rust::xxh64::Xxh64::new(0);
        for n in &names {
            hasher.update(n.as_bytes());
        }
        // 32 bits in unpadded hex, the form of Elasticsearch's values (not their value).
        let digest = hasher.digest();
        let hash = format!("{:x}", (digest ^ (digest >> 32)) as u32);
        let weight = g.metrics.len() as u64;
        let mut create = Map::new();
        create.insert("_index".into(), Value::from(g.index));
        if !g.unit.is_empty() {
            let params: Map = g.templates.keys().map(|k| (k.clone(), obj! { "unit" => g.unit.as_str() })).collect();
            create.insert("dynamic_template_params".into(), Value::Obj(params));
        }
        create.insert("dynamic_templates".into(), Value::Obj(g.templates));
        let action = obj! { "create" => Value::Obj(create) }.to_json();
        let mut d = Map::new();
        d.insert("@timestamp".into(), Value::from(g.time / 1_000_000));
        if g.start != 0 {
            d.insert("start_timestamp".into(), Value::from(g.start / 1_000_000));
        }
        if !g.unit.is_empty() {
            d.insert("unit".into(), Value::from(g.unit));
        }
        if let Some(t) = g.temporality {
            d.insert("temporality".into(), Value::from(t));
        }
        if let Some((dataset, namespace)) = g.stream {
            d.insert("data_stream".into(), obj! { "type" => "metrics", "dataset" => dataset, "namespace" => namespace });
        }
        d.insert("attributes".into(), Value::Obj(g.attributes));
        d.insert("metrics".into(), Value::Obj(g.metrics));
        if let Some(n) = g.doc_count {
            d.insert("_doc_count".into(), Value::from(clamp(n)));
        }
        d.insert("_metric_names_hash".into(), Value::from(hash));
        let (res, sc) = (&groups.contexts[g.resource], &groups.contexts[g.scope]);
        push_line(out, budget, action, Value::Obj(d), sc, res)?;
        out.weights.push(weight);
    }
    // The documents' points and held contexts (charged as they were kept).
    budget.release_kept();
    Ok(())
}

/// A decoded context rendered for metrics (with its schema URL) for its block's points, or its
/// rejection. Its JSON stays charged until [`release`].
fn finish(ctx: Result<Context, String>, schema: Option<String>, scope: bool, budget: &mut Budget) -> Result<Result<Ctx, String>, Fail> {
    match ctx {
        Ok(mut c) => {
            if schema.is_some() {
                c.schema_url = schema;
            }
            let rendered = render_as(c, scope, true, budget)?;
            let mut h = xxhash_rust::xxh3::Xxh3::with_seed(seed());
            for part in [Some(&rendered.json), rendered.dataset.as_ref(), rendered.namespace.as_ref(), rendered.index.as_ref()] {
                match part {
                    Some(p) => {
                        h.update(&(p.len() as u64 + 1).to_le_bytes());
                        h.update(p.as_bytes());
                    }
                    None => h.update(&0u64.to_le_bytes()),
                }
            }
            Ok(Ok(Ctx { rendered, id: h.digest128() }))
        }
        Err(why) => {
            budget.record_done();
            Ok(Err(why))
        }
    }
}

/// A block's context given back as its block ends (a document that uses it holds its own copy).
fn release(c: &Result<Ctx, String>, budget: &mut Budget) {
    if let Ok(c) = c {
        budget.sent(c.rendered.json.len());
    }
}

/// A point's outcome: added to its document (its charge kept) or rejected (given back).
fn take(out: &mut Batch, budget: &mut Budget, groups: &mut Groups, at: &At<'_>, m: &Metric, raw: Step<Raw>) -> Result<(), Fail> {
    let kept = match (raw, at.resource, at.scope) {
        (Step::Stop(f), _, _) => return Err(f),
        (_, Err(why), _) | (_, _, Err(why)) => {
            out.reject(why.clone());
            false
        }
        (Step::Reject(Rejected(why)), _, _) => {
            out.reject(why);
            false
        }
        (Step::Ok(raw), Ok(res), Ok(sc)) => add(out, budget, groups, m, raw, at, res, sc)?,
    };
    if kept { budget.keep() } else { budget.record_done() }
    Ok(())
}

/// Elasticsearch's answer message for `rejected` data points and their reasons.
pub fn message(rejected: u64, reasons: &[String]) -> String {
    let lines: String = reasons.iter().map(|r| format!(" - {r}\n")).collect();
    format!("Ignored {rejected} data points due to the following reasons:\n{lines}")
}

// --- protobuf ---------------------------------------------------------------------------------

macro_rules! wire_m {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(m) => return Step::Stop(Fail::from(m)),
        }
    };
}

macro_rules! step_m {
    ($e:expr) => {
        match $e {
            Step::Ok(v) => v,
            Step::Reject(r) => return Step::Reject(r),
            Step::Stop(f) => return Step::Stop(f),
        }
    };
}

/// A repeated `fixed64` or `double`, packed or not, each entry charged.
fn fixed64s(w: Wire<'_>, out: &mut Vec<u64>, budget: &mut Budget) -> Step<()> {
    match w {
        Wire::Bytes(b) => {
            if b.len() % 8 != 0 {
                return Step::Stop(Fail::Malformed("a packed fixed64 field isn't a multiple of 8 bytes".into()));
            }
            for c in b.as_chunks::<8>().0 {
                step_m!(budget.value(0));
                out.push(u64::from_le_bytes(*c));
            }
        }
        w => {
            step_m!(budget.value(0));
            out.push(wire_m!(w.uint()));
        }
    }
    Step::Ok(())
}

/// A repeated `uint64`, packed or not, each entry charged.
fn varints(w: Wire<'_>, out: &mut Vec<u64>, budget: &mut Budget) -> Step<()> {
    match w {
        Wire::Bytes(mut b) => {
            while !b.is_empty() {
                step_m!(budget.value(0));
                out.push(wire_m!(varint(&mut b)));
            }
        }
        w => {
            step_m!(budget.value(0));
            out.push(wire_m!(w.uint()));
        }
    }
    Step::Ok(())
}

fn sint32(v: u64) -> i64 {
    let v = v as u32;
    i64::from((v >> 1) as i32 ^ -((v & 1) as i32))
}

/// `Buckets { sint32 offset = 1; repeated uint64 bucket_counts = 2; }`.
fn buckets_pb(b: &[u8], budget: &mut Budget) -> Step<(i64, Vec<u64>)> {
    let mut out = (0, Vec::new());
    for f in Fields::new(b) {
        let (n, w) = wire_m!(f);
        match n {
            1 => out.0 = sint32(wire_m!(w.uint())),
            2 => step_m!(varints(w, &mut out.1, budget)),
            _ => {}
        }
    }
    Step::Ok(out)
}

/// A `NumberDataPoint`, `HistogramDataPoint`, `ExponentialHistogramDataPoint` or
/// `SummaryDataPoint` (each has `start_time_unix_nano = 2`, `time_unix_nano = 3`; the rest by
/// shape, below).
fn point_pb(b: &[u8], shape: Shape, budget: &mut Budget, batch: &mut Batch) -> Step<Raw> {
    let mut r = Raw::default();
    let attributes = match shape {
        Shape::Gauge | Shape::Sum | Shape::Summary => 7,
        Shape::Histogram => 9,
        Shape::Exponential => 1,
    };
    for f in Fields::new(b) {
        let (n, w) = wire_m!(f);
        match (shape, n) {
            (_, n) if n == attributes => {
                if let Some((k, v)) = step_m!(key_value_pb(wire_m!(w.bytes()), 1, budget, batch)) {
                    add_attribute(&mut r.attributes, &mut r.dropped, k, v);
                }
            }
            (_, 2) => r.start = wire_m!(w.uint()),
            (_, 3) => r.time = wire_m!(w.uint()),
            (Shape::Gauge | Shape::Sum, 4) => (r.double, r.int) = (Some(f64::from_bits(wire_m!(w.uint()))), None),
            (Shape::Gauge | Shape::Sum, 6) => (r.double, r.int) = (None, Some(wire_m!(w.uint()) as i64)),
            (Shape::Histogram | Shape::Exponential | Shape::Summary, 4) => r.count = wire_m!(w.uint()),
            (Shape::Histogram | Shape::Exponential | Shape::Summary, 5) => r.sum = Some(f64::from_bits(wire_m!(w.uint()))),
            (Shape::Histogram, 6) => step_m!(fixed64s(w, &mut r.buckets, budget)),
            (Shape::Histogram, 7) => {
                let mut bits = Vec::new();
                step_m!(fixed64s(w, &mut bits, budget));
                r.bounds.extend(bits.into_iter().map(f64::from_bits));
            }
            (Shape::Exponential, 6) => r.scale = sint32(wire_m!(w.uint())),
            (Shape::Exponential, 7) => r.zero = wire_m!(w.uint()),
            (Shape::Exponential, 8) => r.positive = step_m!(buckets_pb(wire_m!(w.bytes()), budget)),
            (Shape::Exponential, 9) => r.negative = step_m!(buckets_pb(wire_m!(w.bytes()), budget)),
            (Shape::Histogram, 11) | (Shape::Exponential, 12) => r.min = Some(f64::from_bits(wire_m!(w.uint()))),
            (Shape::Histogram, 12) | (Shape::Exponential, 13) => r.max = Some(f64::from_bits(wire_m!(w.uint()))),
            (Shape::Exponential, 14) => r.zero_threshold = f64::from_bits(wire_m!(w.uint())),
            _ => {}
        }
    }
    Step::Ok(r)
}

/// A `Metric` (`name = 1`, `unit = 3`; its data: `gauge = 5`, `sum = 7`, `histogram = 9`,
/// `exponential_histogram = 10`, `summary = 11`, each with `data_points = 1`, and
/// `aggregation_temporality = 2` and (a sum's) `is_monotonic = 3`).
fn metric_pb(b: &[u8], out: &mut Batch, budget: &mut Budget, groups: &mut Groups, at: &At<'_>) -> Result<(), Fail> {
    let (mut name, mut unit) = (None, String::new());
    for f in Fields::new(b) {
        let (n, w) = f?;
        match n {
            1 => name = Some(name_text(w.string()?, budget, out)?).filter(|n| !n.is_empty()),
            3 => unit = name_text(w.string()?, budget, out)?,
            _ => {}
        }
    }
    for f in Fields::new(b) {
        let (n, w) = f?;
        let shape = match n {
            5 => Shape::Gauge,
            7 => Shape::Sum,
            9 => Shape::Histogram,
            10 => Shape::Exponential,
            11 => Shape::Summary,
            _ => continue,
        };
        let data = w.bytes()?;
        let mut m = Metric { name: name.clone(), unit: unit.clone(), shape, temporality: 0, monotonic: false };
        for g in Fields::new(data) {
            let (gn, gw) = g?;
            match gn {
                2 if shape != Shape::Gauge && shape != Shape::Summary => m.temporality = gw.uint()?,
                3 if shape == Shape::Sum => m.monotonic = gw.uint()? != 0,
                _ => {}
            }
        }
        for g in Fields::new(data) {
            let (gn, gw) = g?;
            if gn == 1 {
                // A nameless metric's points are counted, never decoded.
                let raw = if m.name.is_none() { Step::Reject(Rejected(NAMELESS.into())) } else { point_pb(gw.bytes()?, shape, budget, out) };
                take(out, budget, groups, at, &m, raw)?;
            }
        }
    }
    Ok(())
}

/// The documents of an `ExportMetricsServiceRequest` in protobuf (`resource_metrics = 1`; each
/// `ResourceMetrics`: `resource = 1`, `scope_metrics = 2`, `schema_url = 3`; each
/// `ScopeMetrics`: `scope = 1`, `metrics = 2`, `schema_url = 3`), a scope at a time.
/// A point without a timestamp is rejected (counted): `_now_ms` isn't used.
pub fn from_protobuf(body: &[u8], _now_ms: i64, budget: &mut Budget) -> Result<Batch, Fail> {
    let mut out = Batch::default();
    let mut groups = Groups::default();
    for f in Fields::new(body) {
        let (n, w) = f?;
        if n != 1 {
            continue;
        }
        let rm = w.bytes()?;
        let mut ctx: Result<Context, String> = Ok(Context::default());
        let mut schema = None;
        for g in Fields::new(rm) {
            let (gn, gw) = g?;
            match gn {
                1 => ctx = context_or(context_pb(gw.bytes()?, false, budget, &mut out))?,
                3 => schema = Some(text(gw.string()?, budget, &mut out)?),
                _ => {}
            }
        }
        let resource = finish(ctx, schema, false, budget)?;
        for g in Fields::new(rm) {
            let (gn, gw) = g?;
            if gn != 2 {
                continue;
            }
            let sm = gw.bytes()?;
            let mut ctx: Result<Context, String> = Ok(Context::default());
            let mut schema = None;
            for h in Fields::new(sm) {
                let (hn, hw) = h?;
                match hn {
                    1 => ctx = context_or(context_pb(hw.bytes()?, true, budget, &mut out))?,
                    3 => schema = Some(text(hw.string()?, budget, &mut out)?),
                    _ => {}
                }
            }
            let route = ctx.as_ref().ok().and_then(scope_route);
            let scope = finish(ctx, schema, true, budget)?;
            let at = At { resource: &resource, scope: &scope, route };
            for h in Fields::new(sm) {
                let (hn, hw) = h?;
                if hn == 2 {
                    metric_pb(hw.bytes()?, &mut out, budget, &mut groups, &at)?;
                }
            }
            release(&scope, budget);
        }
        release(&resource, budget);
    }
    flush(&mut out, budget, groups)?;
    Ok(out.finish())
}

// --- JSON -----------------------------------------------------------------------------------

/// A JSON number, or the strings OTLP/JSON writes for the rest (`"NaN"`, `"Infinity"`).
fn f64_json(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
}

fn enum_json(v: Option<&Value>) -> u64 {
    match v.and_then(Value::as_str) {
        Some(s) if s.ends_with("DELTA") => DELTA,
        Some(s) if s.ends_with("CUMULATIVE") => CUMULATIVE,
        Some(s) => s.parse().unwrap_or(0),
        None => uint_json(v),
    }
}

fn uints_json(v: Option<&Value>, out: &mut Vec<u64>, budget: &mut Budget) -> Step<()> {
    for x in v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        step_m!(budget.value(0));
        out.push(uint_json(Some(x)));
    }
    Step::Ok(())
}

fn buckets_json(v: Option<&Value>, budget: &mut Budget) -> Step<(i64, Vec<u64>)> {
    let Some(v) = v else { return Step::Ok((0, Vec::new())) };
    let offset = v.get("offset").and_then(|o| o.as_i64().or_else(|| o.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0);
    let mut counts = Vec::new();
    step_m!(uints_json(get(v, "bucketCounts", "bucket_counts"), &mut counts, budget));
    Step::Ok((offset.clamp(i64::from(i32::MIN), i64::from(i32::MAX)), counts))
}

fn point_json(v: &Value, budget: &mut Budget, batch: &mut Batch) -> Step<Raw> {
    let mut r = Raw {
        time: uint_json(get(v, "timeUnixNano", "time_unix_nano")),
        start: uint_json(get(v, "startTimeUnixNano", "start_time_unix_nano")),
        count: uint_json(v.get("count")),
        sum: f64_json(v.get("sum")),
        zero: uint_json(get(v, "zeroCount", "zero_count")),
        zero_threshold: f64_json(get(v, "zeroThreshold", "zero_threshold")).unwrap_or(0.0),
        min: f64_json(v.get("min")),
        max: f64_json(v.get("max")),
        scale: v.get("scale").and_then(Value::as_i64).unwrap_or(0),
        ..Raw::default()
    };
    if let Some(d) = get(v, "asDouble", "as_double") {
        r.double = Some(f64_json(Some(d)).unwrap_or(f64::NAN));
    } else if let Some(i) = get(v, "asInt", "as_int") {
        r.int = i.as_i64().or_else(|| i.as_str().and_then(|s| s.parse().ok()));
    }
    step_m!(attributes_json(v.get("attributes"), &mut r.attributes, &mut r.dropped, budget, batch));
    step_m!(uints_json(get(v, "bucketCounts", "bucket_counts"), &mut r.buckets, budget));
    for b in get(v, "explicitBounds", "explicit_bounds").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        step_m!(budget.value(0));
        r.bounds.push(f64_json(Some(b)).unwrap_or(f64::NAN));
    }
    r.positive = step_m!(buckets_json(v.get("positive"), budget));
    r.negative = step_m!(buckets_json(v.get("negative"), budget));
    Step::Ok(r)
}

fn metric_json(v: &Value, out: &mut Batch, budget: &mut Budget, groups: &mut Groups, at: &At<'_>) -> Result<(), Fail> {
    let name = v.get("name").and_then(Value::as_str).map(|n| name_text(n, budget, out)).transpose()?.filter(|n| !n.is_empty());
    let unit = v.get("unit").and_then(Value::as_str).map(|u| name_text(u, budget, out)).transpose()?.unwrap_or_default();
    let shapes = [
        ("gauge", "gauge", Shape::Gauge),
        ("sum", "sum", Shape::Sum),
        ("histogram", "histogram", Shape::Histogram),
        ("exponentialHistogram", "exponential_histogram", Shape::Exponential),
        ("summary", "summary", Shape::Summary),
    ];
    for (camel, snake, shape) in shapes {
        let Some(data) = get(v, camel, snake) else { continue };
        let m = Metric {
            name: name.clone(),
            unit: unit.clone(),
            shape,
            temporality: if matches!(shape, Shape::Gauge | Shape::Summary) { 0 } else { enum_json(get(data, "aggregationTemporality", "aggregation_temporality")) },
            monotonic: shape == Shape::Sum && get(data, "isMonotonic", "is_monotonic").and_then(Value::as_bool).unwrap_or(false),
        };
        for p in get(data, "dataPoints", "data_points").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let raw = if m.name.is_none() { Step::Reject(Rejected(NAMELESS.into())) } else { point_json(p, budget, out) };
            take(out, budget, groups, at, &m, raw)?;
        }
    }
    Ok(())
}

/// The documents of an `ExportMetricsServiceRequest` in OTLP/JSON, from its parsed tree.
pub fn from_json(body: &Value, _now_ms: i64, budget: &mut Budget) -> Result<Batch, Fail> {
    let mut out = Batch::default();
    let mut groups = Groups::default();
    let Some(list) = get(body, "resourceMetrics", "resource_metrics") else { return Ok(out.finish()) };
    let Some(list) = list.as_array() else { return Err(Fail::Malformed("resourceMetrics isn't a list".into())) };
    for rm in list {
        let ctx = context_or(context_json_in(rm.get("resource"), get(rm, "schemaUrl", "schema_url"), false, budget, &mut out))?;
        let resource = finish(ctx, None, false, budget)?;
        for sm in get(rm, "scopeMetrics", "scope_metrics").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let ctx = context_or(context_json_in(sm.get("scope"), get(sm, "schemaUrl", "schema_url"), true, budget, &mut out))?;
            let route = ctx.as_ref().ok().and_then(scope_route);
            let scope = finish(ctx, None, true, budget)?;
            let at = At { resource: &resource, scope: &scope, route };
            for m in sm.get("metrics").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
                metric_json(m, &mut out, budget, &mut groups, &at)?;
            }
            release(&scope, budget);
        }
        release(&resource, budget);
    }
    flush(&mut out, budget, groups)?;
    Ok(out.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::breaker::{MemoryBudget, Reservation};

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn field(n: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(u64::from(n) << 3 | 2, &mut out);
        varint(payload.len() as u64, &mut out);
        out.extend_from_slice(payload);
        out
    }
    fn fixed64(n: u32, v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        varint(u64::from(n) << 3 | 1, &mut out);
        out.extend_from_slice(&v.to_le_bytes());
        out
    }
    fn uint(n: u32, v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        varint(u64::from(n) << 3, &mut out);
        varint(v, &mut out);
        out
    }
    fn string_kv(k: &str, v: &str) -> Vec<u8> {
        [field(1, k.as_bytes()), field(2, &field(1, v.as_bytes()))].concat()
    }
    fn budget() -> Budget {
        Budget::new(Reservation::new(MemoryBudget::new(u64::MAX)))
    }
    fn docs(b: &Batch) -> Vec<(Value, Value)> {
        let all: String = b.chunks.concat();
        let lines: Vec<&str> = all.lines().collect();
        lines.chunks(2).map(|c| (crate::json::parse(c[0].as_bytes()).unwrap().unwrap(), crate::json::parse(c[1].as_bytes()).unwrap().unwrap())).collect()
    }
    fn request(scope_name: &str, metrics: &[Vec<u8>]) -> Vec<u8> {
        let mut sm = field(1, &field(1, scope_name.as_bytes()));
        for m in metrics {
            sm.extend(field(2, m));
        }
        field(1, &[field(1, &field(1, &string_kv("service.name", "checkout"))), field(2, &sm)].concat())
    }

    const T: u64 = 1_700_000_000_000_000_000;

    #[test]
    fn protobuf_and_json_points_become_the_same_grouped_documents() {
        let attr = field(7, &string_kv("host", "a"));
        let gauge = [field(1, b"cpu"), field(3, b"1"), field(5, &field(1, &[fixed64(3, T), fixed64(4, 0.5f64.to_bits()), attr.clone()].concat()))].concat();
        let sum = [field(1, b"requests"), field(3, b"1"), field(7, &[field(1, &[fixed64(3, T), fixed64(6, 7), attr].concat()), uint(2, 2), uint(3, 1)].concat())].concat();
        let bounds: Vec<u8> = [1.0f64, 10.0].iter().flat_map(|b| b.to_le_bytes()).collect();
        let counts: Vec<u8> = [2u64, 0, 3].iter().flat_map(|c| c.to_le_bytes()).collect();
        let hist = [
            field(1, b"latency"),
            field(3, b"ms"),
            field(9, &[field(1, &[fixed64(2, T - 1_000_000_000), fixed64(3, T), fixed64(4, 5), fixed64(5, 40f64.to_bits()), field(6, &counts), field(7, &bounds), fixed64(11, 0.2f64.to_bits()), fixed64(12, 12f64.to_bits())].concat()), uint(2, 1)].concat()),
        ]
        .concat();
        let pb = from_protobuf(&request("github.com/open-telemetry/opentelemetry-collector-contrib/receiver/hostmetricsreceiver/internal/scraper/cpuscraper", &[gauge, sum, hist]), 0, &mut budget()).unwrap();
        let json = crate::json::parse(
            br#"{"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"checkout"}}]},"scopeMetrics":[{
                "scope":{"name":"github.com/open-telemetry/opentelemetry-collector-contrib/receiver/hostmetricsreceiver/internal/scraper/cpuscraper"},"metrics":[
                {"name":"cpu","unit":"1","gauge":{"dataPoints":[{"timeUnixNano":"1700000000000000000","asDouble":0.5,"attributes":[{"key":"host","value":{"stringValue":"a"}}]}]}},
                {"name":"requests","unit":"1","sum":{"aggregationTemporality":"AGGREGATION_TEMPORALITY_CUMULATIVE","isMonotonic":true,"dataPoints":[{"timeUnixNano":"1700000000000000000","asInt":"7","attributes":[{"key":"host","value":{"stringValue":"a"}}]}]}},
                {"name":"latency","unit":"ms","histogram":{"aggregationTemporality":1,"dataPoints":[{"startTimeUnixNano":"1699999999000000000","timeUnixNano":"1700000000000000000","count":"5","sum":40,"bucketCounts":["2","0","3"],"explicitBounds":[1,10],"min":0.2,"max":12}]}}]}]}]}"#,
        )
        .unwrap()
        .unwrap();
        let js = from_json(&json, 0, &mut budget()).unwrap();
        let (a, b) = (docs(&pb), docs(&js));
        assert_eq!(a, b);
        // The gauge and the counter are apart: the counter carries its temporality.
        assert_eq!((a.len(), pb.weights.clone(), pb.rejected), (3, vec![1, 1, 1], 0));
        let (action, doc) = &a[0];
        assert_eq!(action.pointer(&["create", "_index"]).and_then(Value::as_str), Some("metrics-hostmetricsreceiver.otel-default"));
        assert_eq!(action.pointer(&["create", "dynamic_templates", "metrics.cpu"]).and_then(Value::as_str), Some("gauge_double"));
        assert_eq!(action.pointer(&["create", "dynamic_template_params", "metrics.cpu", "unit"]).and_then(Value::as_str), Some("1"));
        assert_eq!(doc.get("@timestamp").and_then(Value::as_i64), Some(1_700_000_000_000));
        assert_eq!(doc.pointer(&["attributes", "host"]).and_then(Value::as_str), Some("a"));
        let (action, doc) = &a[1];
        assert_eq!(action.pointer(&["create", "dynamic_templates", "metrics.requests"]).and_then(Value::as_str), Some("counter_long"));
        assert_eq!((doc.pointer(&["metrics", "requests"]).and_then(Value::as_i64), doc.get("temporality").and_then(Value::as_str)), (Some(7), Some("cumulative")));
        let (action, doc) = &a[2];
        assert_eq!(action.pointer(&["create", "dynamic_templates", "metrics.latency"]).and_then(Value::as_str), Some("exponential_histogram"));
        // Centroids 0.5 and 10 at scale 38, the delta histogram's min and max split out of the
        // first and last buckets.
        let ints = |k: &str| doc.pointer(&["metrics", "latency", "positive", k]).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect::<Vec<_>>());
        let at = |v: f64| compute_index(v, MAX_SCALE);
        assert_eq!((ints("indices"), ints("counts")), (Some(vec![at(0.2), at(0.5), at(10.0), at(12.0)]), Some(vec![1, 1, 2, 1])));
        assert_eq!(doc.pointer(&["metrics", "latency", "scale"]).and_then(Value::as_i64), Some(38));
        assert_eq!((doc.get("start_timestamp").and_then(Value::as_i64), doc.get("temporality").and_then(Value::as_str)), (Some(1_699_999_999_000), Some("delta")));
    }

    /// A value's canonical text: keys sorted, numbers as `f64` (so `1` and `1.0` agree).
    fn canon(v: &Value) -> String {
        match v {
            Value::Obj(o) => {
                let mut parts: Vec<String> = o.iter().map(|(k, x)| format!("{}:{}", Value::from(k.as_str()).to_json(), canon(x))).collect();
                parts.sort();
                format!("{{{}}}", parts.join(","))
            }
            Value::Arr(a) => format!("[{}]", a.iter().map(canon).collect::<Vec<_>>().join(",")),
            other => match other.as_f64() {
                Some(f) => format!("{f:?}"),
                None => other.to_json(),
            },
        }
    }

    #[test]
    fn documents_are_elasticsearch_955s_own() {
        // The request `fixtures/capture.py` sent to Elasticsearch 9.5.5's own endpoint, and what
        // it wrote: every document, the type each metric mapped to and the answer. Where roll
        // counts a point 9.5.5 drops or writes for its field to ignore (no timestamp, no name, a
        // key-value list in an array, a scale outside -11..38), the point is rejected here.
        let es = crate::json::parse(include_bytes!("fixtures/es955-metrics.json")).unwrap().unwrap();
        let out = from_protobuf(include_bytes!("fixtures/es955-metrics.pb"), 0, &mut budget()).unwrap();
        let refused_here = ["exp.big"];
        let mut expected: Vec<String> = es
            .get("documents")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter(|d| !refused_here.iter().any(|n| d.pointer(&["source", "metrics", n]).is_some()))
            .map(|d| {
                let mut source = d.get("source").cloned().unwrap();
                if let Value::Obj(o) = &mut source {
                    o.shift_remove("_metric_names_hash");
                }
                format!("{} {}", d.get("index").and_then(Value::as_str).unwrap(), canon(&source))
            })
            .collect();
        let types = es.get("types").and_then(Value::as_object).unwrap();
        let mut got = Vec::new();
        for (action, mut doc) in docs(&out) {
            let hash = doc.get("_metric_names_hash").and_then(Value::as_str).unwrap().to_string();
            assert!(hash.len() <= 8 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{hash}");
            for (field, template) in action.pointer(&["create", "dynamic_templates"]).and_then(Value::as_object).unwrap() {
                let mapped = match template.as_str().unwrap() {
                    "gauge_double" => ("double", Some("gauge")),
                    "gauge_long" => ("long", Some("gauge")),
                    "counter_double" => ("double", Some("counter")),
                    "counter_long" => ("long", Some("counter")),
                    "exponential_histogram" => ("exponential_histogram", Some("histogram")),
                    "summary" => ("aggregate_metric_double", None),
                    t => panic!("template {t}"),
                };
                let es_type = types.get(field.strip_prefix("metrics.").unwrap()).and_then(Value::as_array).unwrap();
                assert_eq!((es_type[0].as_str(), es_type[1].as_str()), (Some(mapped.0), mapped.1), "{field}");
            }
            if let Value::Obj(o) = &mut doc {
                o.shift_remove("_metric_names_hash");
            }
            got.push(format!("{} {}", action.pointer(&["create", "_index"]).and_then(Value::as_str).unwrap(), canon(&doc)));
        }
        expected.sort();
        got.sort();
        assert_eq!(got, expected);
        // 9.5.5's answer, plus the four points it drops uncounted or writes unchecked.
        let es_rejected = es.pointer(&["answer", "rejected"]).and_then(Value::as_i64).unwrap() as u64;
        assert_eq!(out.rejected, es_rejected + 4);
        let message = message(out.rejected, &out.reasons);
        for line in es.pointer(&["answer", "message"]).and_then(Value::as_str).unwrap().lines().skip(1) {
            assert!(message.contains(line), "{line} in {message}");
        }
        assert!(message.starts_with(&format!("Ignored {} data points due to the following reasons:\n", out.rejected)), "{message}");
    }

    #[test]
    fn a_wide_key_value_list_lands_as_an_object_within_its_charge() {
        // A gauge point whose attribute is a key-value list of 16 values of 64 KiB of `<` (what
        // a JSON writer may escape to six bytes each): it lands as an object, under a breaker of
        // a few times the request, with nothing built past what's charged.
        let list: Vec<u8> = (0..16).flat_map(|i| field(1, &string_kv(&format!("k{i}"), &"<".repeat(64 * 1024)))).collect();
        let point = [fixed64(3, T), fixed64(6, 1), field(7, &[field(1, b"labels"), field(2, &field(6, &list))].concat())].concat();
        let body = request("lib", &[[field(1, b"g"), field(5, &field(1, &point))].concat()]);
        let mut b = Budget::new(Reservation::new(MemoryBudget::new(6 * body.len() as u64)));
        let out = from_protobuf(&body, 0, &mut b).unwrap();
        let (_, doc) = &docs(&out)[0];
        assert_eq!(doc.pointer(&["attributes", "labels"]).and_then(Value::as_object).map(|o| o.len()), Some(16));
    }

    #[test]
    fn a_scopes_documents_are_charged_as_they_are_built() {
        // 2,000 gauge points with their own timestamps (a document each) and a 4 KiB name: what
        // the documents hold, not just their values, stops it under a small breaker.
        let points: Vec<u8> = (0..2_000u64).flat_map(|i| field(1, &[fixed64(3, T + i * 1_000_000), fixed64(6, 1)].concat())).collect();
        let metric = [field(1, &[b'n'; 4096]), field(5, &points)].concat();
        let mut b = Budget::new(Reservation::new(MemoryBudget::new(256 * 1024)));
        assert!(matches!(from_protobuf(&request("lib", &[metric]), 0, &mut b), Err(Fail::Tripped(_))));
        // 200,000 empty resource blocks (3.4 MB of contexts if each were held): each block's
        // context goes as the block ends, and none is held, since no point uses it.
        let limit = MemoryBudget::new(1024 * 1024);
        let mut b = Budget::new(Reservation::new(limit.clone()));
        let out = from_protobuf(&[0x0a, 0x00].repeat(200_000), 0, &mut b).unwrap();
        assert_eq!((out.accepted, out.rejected), (0, 0));
        assert!(limit.used() <= 64 * 1024, "{} held after empty blocks", limit.used());
        // A point past MAX_VALUES (buckets included) is rejected before it's built further.
        let wide: Vec<u8> = (0..super::super::logs::MAX_VALUES + 1).flat_map(|_| 1u64.to_le_bytes()).collect();
        let wide = [field(1, b"w"), field(9, &[field(1, &[fixed64(3, T), field(6, &wide)].concat()), uint(2, 1)].concat())].concat();
        let out = from_protobuf(&request("lib", &[wide]), 0, &mut budget()).unwrap();
        assert_eq!((out.accepted, out.rejected), (0, 1));
    }
}
