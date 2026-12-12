//! `_bulk`: NDJSON action/metadata lines and sources (`BulkRequestParser`), every action
//! (`index`, `create`, `update`, `delete`) run through the shared write path in request order,
//! per-item results and errors exactly as Elasticsearch renders them (`errors` first, then
//! `took`, then `items`).

use crate::api::document;
use crate::api::update::{self, UpdateBody};
use crate::api::Reply;
use crate::error::{EsError, EsResult};
use crate::fetch::FetchSource;
use crate::json::{Map, Value};
use crate::rest::Ctx;
use crate::write::{self, Action, RefreshPolicy, WriteArgs};
use bytes::Bytes;

/// One parsed bulk item.
pub struct Item {
    pub action: Action,
    pub index: Option<String>,
    pub args: WriteArgs,
    pub retry_on_conflict: i64,
    pub source: Option<FetchSource>,
    /// The source line (index/create) or update body.
    pub data: Bytes,
}

fn token_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "VALUE_NULL",
        Value::Bool(_) => "VALUE_BOOLEAN",
        Value::Num(_) => "VALUE_NUMBER",
        Value::Str(_) => "VALUE_STRING",
        Value::Arr(_) => "START_ARRAY",
        Value::Obj(_) => "START_OBJECT",
    }
}

/// `dynamic_template_params` maps field paths to `{param: text}`; a param's value is read as
/// text, so a null, array or object fails the whole request (a field's value that isn't an
/// object carries no params).
fn check_template_params(params: &Map, line: &[u8], action: &str) -> EsResult<()> {
    use crate::json::locate::{Seg, Target, locate};
    for (field, v) in params {
        let Value::Obj(p) = v else { continue };
        for (k, pv) in p {
            if matches!(pv, Value::Null | Value::Arr(_) | Value::Obj(_)) {
                let path = [Seg::Key(action), Seg::Key("dynamic_template_params"), Seg::Key(field), Seg::Key(k)];
                let (l, c) = locate(line, &path, Target::Value).unwrap_or((1, 1));
                return Err(EsError::illegal_argument(format!("Expected text at {l}:{c} but found {}", token_name(pv))));
            }
        }
    }
    Ok(())
}

fn trim_cr(b: &[u8]) -> &[u8] {
    if b.last() == Some(&b'\r') { &b[..b.len() - 1] } else { b }
}

/// Parses a bulk body with the request-level defaults.
/// `only_id`: a connector sync's bulk ([`crate::xpack::internal::index_only`]), whose action
/// lines may name nothing but `_id`.
pub fn parse(data: &Bytes, defaults: &WriteArgs, default_index: Option<&str>, default_source: Option<&FetchSource>, allow_explicit_index: bool, only_id: bool) -> EsResult<Vec<Item>> {
    let mut items = Vec::new();
    let mut from = 0usize;
    let mut line = 0usize;
    let n = data.len();
    let next_marker = |from: usize| memchr::memchr(b'\n', &data[from..]).map(|i| from + i);
    loop {
        let Some(nl) = next_marker(from) else {
            if data[from..].iter().any(|b| !b.is_ascii_whitespace()) {
                return Err(EsError::illegal_argument("The bulk request must be terminated by a newline [\\n]"));
            }
            break;
        };
        line += 1;
        let action_line = trim_cr(&data[from..nl]);
        from = nl + 1;
        let v = match crate::json::parse(action_line) {
            Ok(Some(v)) => v,
            Ok(None) => continue,
            Err(e) => return Err(e.into()),
        };
        let Value::Obj(m) = &v else {
            return Err(EsError::illegal_argument(format!("Malformed action/metadata line [{line}], expected START_OBJECT but found [{}]", token_name(&v))));
        };
        let Some((action_name, meta)) = m.iter().next() else {
            return Err(EsError::illegal_argument(format!("Malformed action/metadata line [{line}], expected FIELD_NAME but found [END_OBJECT]")));
        };
        if m.len() > 1 {
            let second = m.keys().nth(1).map(String::as_str).unwrap_or("");
            let _ = second;
            return Err(EsError::illegal_argument(format!("Malformed action/metadata line [{line}], expected END_OBJECT but found [FIELD_NAME]")));
        }
        let action = match action_name.as_str() {
            "index" => Action::Index,
            "create" => Action::Create,
            "update" => Action::Update,
            "delete" => Action::Delete,
            other => {
                return Err(EsError::illegal_argument(format!(
                    "Malformed action/metadata line [{line}], expected field [create], [delete], [index] or [update] but found [{other}]"
                )));
            }
        };
        let mut args = defaults.clone();
        args.id = None;
        let mut index = default_index.map(str::to_string);
        let mut retry = 0i64;
        let mut source = default_source.cloned();
        match meta {
            Value::Obj(meta) => {
                for (k, x) in meta {
                    if only_id && k != "_id" {
                        return Err(EsError::illegal_argument(format!("this bulk request's action lines may only name [_id], not [{k}]")));
                    }
                    if let Value::Arr(_) = x {
                        return Err(EsError::illegal_argument(format!("Malformed action/metadata line [{line}], expected a simple value for field [{k}] but found [START_ARRAY]")));
                    }
                    if let Value::Obj(_) = x
                        && k != "_source"
                        && k != "dynamic_templates"
                        && k != "dynamic_template_params"
                    {
                        return Err(EsError::illegal_argument(format!("Malformed action/metadata line [{line}], expected a simple value for field [{k}] but found [START_OBJECT]")));
                    }
                    if x.is_null() {
                        continue;
                    }
                    let text = || x.as_str().map(str::to_string).unwrap_or_else(|| x.to_es_string());
                    let long = || -> EsResult<i64> {
                        match x {
                            Value::Num(n) => n.as_i64().ok_or_else(|| EsError::illegal_argument(format!("Value [{}] is out of range for a long", x.to_es_string()))),
                            Value::Str(s) => s.parse::<i64>().map_err(|_| EsError::number_format(s)),
                            _ => Err(EsError::illegal_argument(format!("Current token ({}) not numeric", token_name(x)))),
                        }
                    };
                    match k.as_str() {
                        "_index" => {
                            if !allow_explicit_index {
                                return Err(EsError::illegal_argument("explicit index in bulk is not allowed"));
                            }
                            index = Some(text());
                        }
                        "_id" => args.id = Some(text()),
                        "routing" => args.routing = Some(text()),
                        "op_type" => match text().as_str() {
                            "create" => args.create = true,
                            "index" => args.create = false,
                            o => return Err(EsError::illegal_argument(format!("opType must be 'create' or 'index', found: [{o}]"))),
                        },
                        "version" => args.version = Some(long()?),
                        "version_type" => args.version_type = Some(write::parse_version_type(&text())?),
                        "if_seq_no" => args.if_seq_no = Some(long()?),
                        "if_primary_term" => args.if_primary_term = Some(long()?),
                        "retry_on_conflict" => retry = long()?,
                        "pipeline" => args.pipeline = Some(text()),
                        "_source" => source = Some(FetchSource::from_value(x)?),
                        "require_alias" => args.require_alias = crate::units::parse_bool(&text())?,
                        "require_data_stream" => args.require_data_stream = crate::units::parse_bool(&text())?,
                        "list_executed_pipelines" => args.list_executed_pipelines = crate::units::parse_bool(&text())?,
                        // Objects only: a simple value is an unknown parameter.
                        "dynamic_templates" if x.as_object().is_some() => args.dynamic_templates = x.as_object().cloned(),
                        "dynamic_template_params" if let Some(p) = x.as_object() => {
                            check_template_params(p, action_line, action_name)?;
                            args.dynamic_template_params = Some(p.clone());
                        }
                        "_type" => {}
                        other => return Err(EsError::illegal_argument(format!("Action/metadata line [{line}] contains an unknown parameter [{other}]"))),
                    }
                }
            }
            other => {
                return Err(EsError::illegal_argument(format!(
                    "Malformed action/metadata line [{line}], expected START_OBJECT or END_OBJECT but found [{}]",
                    token_name(other)
                )));
            }
        }
        if action == Action::Create {
            args.create = true;
        }
        // An index action with `op_type: create` is a create (`IndexRequest.opType`).
        let action = if action == Action::Index && args.create { Action::Create } else { action };
        if action == Action::Delete {
            items.push(Item { action, index, args, retry_on_conflict: retry, source, data: Bytes::new() });
            continue;
        }
        let Some(nl) = next_marker(from) else {
            if from < n && data[from..].iter().any(|b| !b.is_ascii_whitespace()) {
                return Err(EsError::illegal_argument("The bulk request must be terminated by a newline [\\n]"));
            }
            break;
        };
        line += 1;
        let body = data.slice(from..from + trim_cr(&data[from..nl]).len());
        from = nl + 1;
        items.push(Item { action, index, args, retry_on_conflict: retry, source, data: body });
    }
    Ok(items)
}

/// `POST /_bulk`, `POST /{index}/_bulk`.
pub async fn bulk(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let start = std::time::Instant::now();
    let refresh = RefreshPolicy::parse(ctx.query("refresh"))?;
    let defaults = WriteArgs {
        routing: ctx.query("routing").filter(|r| !r.is_empty()).map(str::to_string),
        pipeline: ctx.query("pipeline").map(str::to_string),
        require_alias: ctx.bool_param("require_alias", false)?,
        require_data_stream: ctx.bool_param("require_data_stream", false)?,
        list_executed_pipelines: ctx.bool_param("list_executed_pipelines", false)?,
        principal: Some(std::sync::Arc::new(crate::xpack::security::principal(ctx).clone())),
        ..Default::default()
    };
    let default_source = FetchSource::from_params(ctx.query("_source"), ctx.query("_source_includes"), ctx.query("_source_excludes"))?;
    let default_index = ctx.path_param("index").map(str::to_string);
    // A connector's sync ([`crate::xpack::internal::index_only`]): `index` actions into its own
    // index only, or nothing runs.
    let only = crate::xpack::internal::bulk_index_only();
    if let Some(target) = &only
        && default_index.as_ref() != Some(target)
    {
        return Err(EsError::illegal_argument(format!("this bulk request may only write to [{target}]")));
    }
    let mut items = parse(&ctx.body, &defaults, default_index.as_deref(), default_source.as_ref(), only.is_none(), only.is_some())?;
    if only.is_some() && items.iter().any(|it| it.action != Action::Index) {
        return Err(EsError::illegal_argument("this bulk request may only index documents"));
    }
    // Item work runs on other threads, where the task-local isn't seen: each item carries it,
    // so no pipeline moves a document out of the index ([`WriteArgs::index_only`]).
    for it in &mut items {
        it.args.index_only = only.clone();
    }
    // `BulkRequest.validate`.
    let mut errs = Vec::new();
    if items.is_empty() {
        errs.push("no requests added".to_string());
    }
    for it in &items {
        if it.index.is_none() {
            errs.push("index is missing".into());
        }
        if it.action == Action::Delete && it.args.id.is_none() {
            errs.push("id is missing".into());
        }
        if it.action == Action::Update && it.args.id.is_none() {
            errs.push("id is missing".into());
        }
        if it.action == Action::Update && it.args.if_seq_no.is_some() && it.retry_on_conflict > 0 {
            errs.push("compare and write operations can not be retried".into());
        }
    }
    if !errs.is_empty() {
        return Err(EsError::action_request_validation(&errs));
    }
    // The ids index/create items are written with: auto ids are generated here, in item
    // order, so documents can be prepared ahead (in parallel) before their turn.
    let auto: Vec<bool> = items.iter().map(|it| matches!(it.action, Action::Index | Action::Create) && it.args.id.is_none()).collect();
    let ids: Vec<Option<String>> = items
        .iter()
        .zip(&auto)
        .map(|(it, &a)| if a { Some(crate::meta::names::time_based_id()) } else { it.args.id.clone() })
        .collect();
    // OpenSearch Dashboards' tenants: each `.kibana` item goes to its tenant's index or is
    // refused on its own (`indices:data/write/bulk[s]`), as the plugin decides each shard request.
    let mut tenant_denied: Vec<Option<EsError>> = Vec::new();
    if ctx.tenant.get().is_some() {
        for (i, it) in items.iter_mut().enumerate() {
            let Some(index) = it.index.clone() else { continue };
            match crate::xpack::security::opensearch::tenants::item(ctx, &index, "indices:data/write/bulk[s]").await {
                Ok(to) => it.index = Some(to),
                Err(e) => {
                    tenant_denied.resize(i + 1, None);
                    tenant_denied[i] = Some(e);
                }
            }
        }
    }
    let mut denied = authorize_items(ctx, &items, &ids);
    if !tenant_denied.is_empty() {
        denied.resize(items.len(), None);
        for (i, e) in tenant_denied.into_iter().enumerate() {
            if e.is_some() {
                denied[i] = e;
            }
        }
    }
    let mut items = items;
    let mut embed_failed = embed_ahead(ctx, &mut items, &denied).await;
    let items = items;
    let stop = Stop::of_thread();
    let mut ahead = super::bulk_ahead::Ahead::new(ctx.cluster, &items, &ids);
    // Index items with a document prepared ahead are applied with the other items of their
    // shard, the shards in parallel (Elasticsearch's shard-level bulk requests); every other
    // item first waits for the writes queued before it, so each shard sees request order.
    let mut slots: Vec<Option<Slot>> = (0..items.len()).map(|_| None).collect();
    let mut queued: Queue = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(e) = denied.get(i).cloned().flatten() {
            let name = it.index.clone().unwrap_or_default();
            slots[i] = Some(Slot::Done(Err(Box::new((e, crate::meta::resolve::resolve_date_math(&name, ctx.now_ms).unwrap_or(name), ids[i].clone(), None)))));
            continue;
        }
        if let Some(e) = embed_failed[i].take() {
            let name = write::resolve_existing(&ctx.state(), it.index.as_deref().unwrap_or_default()).map_or_else(|| it.index.clone().unwrap_or_default(), |x| x.name.clone());
            slots[i] = Some(Slot::Done(Err(Box::new((e, name, ids[i].clone(), None)))));
            continue;
        }
        if !ahead.has(i) {
            apply_queued(&mut queued, &mut slots, &stop);
        }
        stop.check()?;
        let expr = it.index.clone().unwrap_or_default();
        let generated = auto[i].then(|| ids[i].clone()).flatten();
        let run = {
            let (q, sl, stop) = (&mut queued, &mut slots, &stop);
            let mut take = |idx: &std::sync::Arc<crate::meta::IndexMeta>| ahead.take(ctx.cluster, &items, &ids, i, idx);
            let mut barrier = || {
                apply_queued(q, sl, stop);
                stop.check()
            };
            run_item(ctx, it, &expr, generated, document::Ahead { take: &mut take, defer: Some(&mut barrier) }).await
        };
        match run {
            Run::Done(r) => slots[i] = Some(Slot::Done(r)),
            Run::Ready(w) => queued.push((i, w)),
        }
    }
    apply_queued(&mut queued, &mut slots, &stop);
    stop.check()?;
    // Items are written straight into one pre-rendered JSON array (`json::raw`): about 200
    // bytes each, instead of a tree of maps per item.
    let mut out_items = crate::json::raw::buffer(items.len() * 200 + 2);
    out_items.push(b'[');
    let mut errors = false;
    let mut written: Vec<(String, u32)> = Vec::new();
    for ((i, it), slot) in items.iter().enumerate().zip(slots) {
        let name = it.action.name();
        let r = match slot {
            Some(Slot::Done(r)) => r,
            Some(Slot::Applied(r, id)) => index_result(ctx, it.index.as_deref().unwrap_or_default(), auto[i], Some(id), r),
            None => Err(Box::new((EsError::internal("bulk item was not run"), String::new(), None, None))),
        };
        if i > 0 {
            out_items.push(b',');
        }
        let mut m = Map::new();
        match r {
            Ok((body, uuid, shard, ok)) => {
                let forced = refresh == RefreshPolicy::Immediate && ok;
                if refresh != RefreshPolicy::None && ok {
                    written.push((uuid, shard));
                }
                match body {
                    ItemBody::Write(o) => {
                        o.write_bulk_item(&mut out_items, name, forced);
                        continue;
                    }
                    ItemBody::Tree(mut body) => {
                        if forced && let Value::Obj(b) = &mut body {
                            insert_after(b, "result", "forced_refresh", Value::Bool(true));
                        }
                        m.insert(name.into(), body);
                    }
                }
            }
            Err(b) => {
                let (e, index, id, fs) = *b;
                errors = true;
                // An item that failed on its shard still sent that shard a request, which
                // `refresh` refreshes (`TransportWriteAction`), failed items or not.
                if refresh != RefreshPolicy::None
                    && matches!(
                        e.kind.as_ref(),
                        "version_conflict_engine_exception" | "document_missing_exception" | "document_parsing_exception" | "mapper_parsing_exception" | "strict_dynamic_mapping_exception"
                    )
                    && let Some(id) = &id
                    && let Some(idx) = write::resolve_existing(&ctx.state(), &index)
                {
                    written.push((idx.uuid.clone(), crate::meta::routing::shard_for(&idx, id, it.args.routing.as_deref())));
                }
                let mut im = Map::new();
                im.insert("_index".into(), Value::from(index));
                im.insert("_id".into(), id.map(Value::from).unwrap_or(Value::Null));
                im.insert("status".into(), Value::from(e.status as i64));
                if let Some(f) = fs {
                    im.insert("failure_store".into(), Value::from(f));
                }
                im.insert("error".into(), crate::opensearch::item_error(ctx, &e, false));
                m.insert(name.into(), Value::Obj(im));
            }
        }
        crate::json::write::write_json(&mut out_items, &Value::Obj(m), false);
    }
    out_items.push(b']');
    if !written.is_empty() {
        write::refresh_shards(ctx.cluster, &written)?;
    }
    let mut resp = Map::new();
    resp.insert("errors".into(), Value::Bool(errors));
    resp.insert("took".into(), Value::from(start.elapsed().as_millis() as i64));
    // `BulkResponse.ingestTookInMillis`, reported once a pipeline ran.
    let ingest = ctx.ingest_nanos.load(std::sync::atomic::Ordering::Relaxed);
    if ingest > 0 {
        resp.insert("ingest_took".into(), Value::from((ingest / 1_000_000) as i64));
    }
    // OpenSearch's `BulkResponse.toXContent` writes `took` (and `ingest_took`) before `errors`.
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch
        && let Some(e) = resp.shift_remove("errors")
    {
        resp.insert("errors".into(), e);
    }
    resp.insert("items".into(), crate::json::raw::from_buffer(out_items));
    Reply::ok(Value::Obj(resp))
}

/// Embeds the `semantic_text` values of the request's index and create items in batches, one
/// call per endpoint per batch for all of them (Elasticsearch's `ShardBulkInferenceActionFilter`):
/// their `_inference_fields` are added to their source. Items whose target runs an ingest
/// pipeline are embedded after it, one by one (`write::prepare_checked`). An item whose
/// endpoint failed fails with the endpoint's error (its slot in the answer).
async fn embed_ahead(ctx: &Ctx<'_>, items: &mut [Item], denied: &[Option<EsError>]) -> Vec<Option<EsError>> {
    let mut failed: Vec<Option<EsError>> = items.iter().map(|_| None).collect();
    let st = ctx.state();
    let mut picked: Vec<(usize, std::sync::Arc<crate::meta::IndexMeta>, Map)> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if denied.get(i).is_some_and(Option::is_some) || !matches!(it.action, Action::Index | Action::Create) {
            continue;
        }
        let Some(idx) = it.index.as_deref().and_then(|e| write::resolve_existing(&st, e)) else { continue };
        if !crate::xpack::inference::semantic::has_fields(&idx.mapping) {
            continue;
        }
        let request = it.args.pipeline.as_deref();
        if request.is_some_and(|p| p != "_none") || !super::bulk_ahead::plain_index(&st, &idx, request == Some("_none")) {
            continue;
        }
        let Ok(Some(Value::Obj(doc))) = crate::json::parse(&it.data) else { continue };
        picked.push((i, idx, doc));
    }
    if picked.is_empty() {
        return failed;
    }
    let docs: Vec<(&crate::mapping::Mapping, &Map)> = picked.iter().map(|(_, idx, d)| (&*idx.mapping, d)).collect();
    let results = crate::xpack::inference::semantic::infer_documents(ctx.cluster, &docs).await;
    for ((i, _, doc), r) in picked.iter().zip(results) {
        match r {
            Ok(entries) if !entries.is_empty() => items[*i].data = crate::xpack::inference::semantic::with_inference(&items[*i].data, doc, &entries).0,
            Ok(_) => {}
            Err(e) => failed[*i] = Some(e),
        }
    }
    failed
}

/// The security checks of every item (`security::authorize_writes`): the error of each denied
/// one. Nothing to check (empty) for a principal that skips authorization.
fn authorize_items(ctx: &Ctx, items: &[Item], ids: &[Option<String>]) -> Vec<Option<EsError>> {
    use crate::xpack::security::{self, WriteItem, WriteOp};
    if !security::checks_items(ctx) {
        return Vec::new();
    }
    let st = ctx.state();
    let writes: Vec<WriteItem> = items
        .iter()
        .zip(ids)
        .map(|(it, id)| {
            let expr = it.index.as_deref().unwrap_or_default();
            let name = crate::meta::resolve::resolve_date_math(expr, ctx.now_ms).unwrap_or_else(|_| expr.to_string());
            let op = match it.action {
                Action::Index => WriteOp::Index,
                Action::Create => WriteOp::Create,
                Action::Update => WriteOp::Update,
                Action::Delete => WriteOp::Delete,
            };
            WriteItem::new(&st, name, op, id.as_deref().unwrap_or_default(), it.args.routing.as_deref())
        })
        .collect();
    security::authorize_writes(ctx, &writes)
}

fn insert_after(m: &mut Map, after: &str, key: &str, v: Value) {
    let pos = m.get_index_of(after).map(|i| i + 1).unwrap_or(m.len());
    m.shift_insert(pos, key.to_string(), v);
}

/// Whether an index item failed while its target was being resolved (before an auto id
/// exists): missing or forbidden targets, data stream write rules, timestamps.
fn before_routing(e: &EsError) -> bool {
    matches!(e.kind.as_ref(), "index_not_found_exception" | "resource_not_found_exception" | "timestamp_error" | "invalid_index_name_exception")
        || e.reason().starts_with("only write ops with an op_type of create are allowed in data streams")
}

/// A succeeded item's response: an index, create or delete outcome (rendered straight to
/// JSON, [`write::WriteOutcome::write_bulk_item`]) or an update's tree.
enum ItemBody {
    Write(write::WriteOutcome),
    Tree(Value),
}

/// An item's response, the uuid and shard it was written to and whether it changed anything;
/// or its error: the exception, the index and id it names, and its `failure_store` status.
type ItemResult = Result<(ItemBody, String, u32, bool), Box<(EsError, String, Option<String>, Option<&'static str>)>>;

/// An item's outcome while the request runs: its result, or the outcome of its write applied
/// with its shard's queue (and the id it was written with).
enum Slot {
    Done(ItemResult),
    Applied(EsResult<write::WriteOutcome>, String),
}

/// What running an item gave: its result, or its write, ready to queue.
enum Run {
    Done(ItemResult),
    Ready(Box<document::ReadyWrite>),
}

/// Writes waiting for their shard (item position and write), in request order.
type Queue = Vec<(usize, Box<document::ReadyWrite>)>;

/// The flag a client that disconnects sets ([`crate::rest::handle_shared_admitted`]): the bulk
/// stops at its next item, and each shard's queue at its next write. What was applied stays
/// applied and nothing after it starts, so each shard holds a prefix of its items in request
/// order, as a shard-level bulk that stopped there would. The client is gone, so nobody sees
/// the error; the bulk only gives its slots back sooner.
struct Stop(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

impl Stop {
    /// This thread's: the search control's cancellation flag, when a request set one.
    fn of_thread() -> Stop {
        Stop(search_index::search::ambient_control().and_then(|c| c.cancelled))
    }

    #[inline]
    fn now(&self) -> bool {
        self.0.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn check(&self) -> EsResult<()> {
        if self.now() { Err(EsError::new(400, "task_cancelled_exception", "task cancelled [http channel closed]")) } else { Ok(()) }
    }
}

/// Applies the queued writes, each shard's in order, different shards in parallel on the search
/// pool workers (a single shard's on the calling thread). A shard's writes after `stop` was set
/// aren't applied (their slots stay empty).
fn apply_queued(queued: &mut Queue, slots: &mut [Option<Slot>], stop: &Stop) {
    if queued.is_empty() {
        return;
    }
    let mut shards: Vec<(*const crate::engine::ShardEngine, Queue)> = Vec::new();
    for (i, w) in queued.drain(..) {
        let key = std::sync::Arc::as_ptr(&w.prepared.shard);
        match shards.iter_mut().find(|(k, _)| *k == key) {
            Some((_, q)) => q.push((i, w)),
            None => shards.push((key, vec![(i, w)])),
        }
    }
    let run = |q: Queue| -> Vec<(usize, Slot)> {
        q.into_iter()
            .take_while(|_| !stop.now())
            .map(|(i, w)| {
                let id = w.id.clone();
                (i, Slot::Applied(w.apply(), id))
            })
            .collect()
    };
    if shards.len() == 1 {
        for (i, s) in run(shards.pop().map(|(_, q)| q).unwrap_or_default()) {
            slots[i] = Some(s);
        }
        return;
    }
    let work: Vec<parking_lot::Mutex<Queue>> = shards.into_iter().map(|(_, q)| parking_lot::Mutex::new(q)).collect();
    let done: Vec<parking_lot::Mutex<Vec<(usize, Slot)>>> = work.iter().map(|_| parking_lot::Mutex::new(Vec::new())).collect();
    let opensearch = crate::opensearch::active();
    let helpers = search_index::search::pool::cores().saturating_sub(1).min(work.len() - 1);
    search_index::search::pool::for_each_index(search_index::search::pool::Kind::BulkApply, work.len(), helpers, &|g| {
        crate::opensearch::with(opensearch, || *done[g].lock() = run(std::mem::take(&mut *work[g].lock())));
    });
    for (i, s) in done.into_iter().flat_map(parking_lot::Mutex::into_inner) {
        slots[i] = Some(s);
    }
}

/// An index or create item's result from its write's outcome.
fn index_result(ctx: &Ctx<'_>, expr: &str, auto_id: bool, id: Option<String>, r: EsResult<write::WriteOutcome>) -> ItemResult {
    match r {
        Ok(mut o) => {
            let ok = o.result != "noop";
            let (uuid, shard) = (std::mem::take(&mut o.uuid), o.shard);
            Ok((ItemBody::Write(o), uuid, shard, ok))
        }
        Err(e) => {
            let idx = target_name(&e, expr);
            // Time series ids are generated from the document: items name the id once
            // it is known (a version conflict says it), `null` before.
            let id = if auto_id && write::resolve_existing(&ctx.state(), expr).is_some_and(|i| crate::engine::tsdb::is_time_series(&i)) {
                (e.kind == "version_conflict_engine_exception").then(|| e.reason().strip_prefix('[').and_then(|r| r.split(']').next()).map(str::to_string)).flatten()
            } else if auto_id && before_routing(&e) {
                // Ids are generated once the target index is known.
                None
            } else {
                id
            };
            // A data stream without a failure store says so (on the item).
            let mut e = e;
            let fs = e.take_trailing("failure_store").map(|_| "not_enabled");
            // Document failures name the concrete index they were written to.
            let idx = match fs {
                // Timestamp errors happen before a backing index is chosen.
                Some(_) if e.kind == "timestamp_error" => expr.to_string(),
                Some(_) => write::resolve_existing(&ctx.state(), expr).map(|i| i.name.clone()).unwrap_or(idx),
                None => idx,
            };
            Err(Box::new((e, idx, id, fs)))
        }
    }
}

/// The index an item's error names: a resolved index named by the error (an ingest failure
/// after a pipeline re-targeted the document names the new target), otherwise the expression.
fn target_name(e: &EsError, expr: &str) -> String {
    if let Some(i) = e.hidden("item_index").and_then(Value::as_str) {
        return i.to_string();
    }
    e.meta().iter().find(|(k, _)| k == "index").and_then(|(_, v)| v.as_str().map(str::to_string)).unwrap_or_else(|| expr.to_string())
}

/// Runs one item; `generated`: the auto id of an index/create item without one, `ahead`: its
/// document prepared ahead, if any (an index write ready to apply comes back as [`Run::Ready`]).
async fn run_item(ctx: &Ctx<'_>, it: &Item, expr: &str, generated: Option<String>, ahead: document::Ahead<'_>) -> Run {
    match it.action {
        Action::Index | Action::Create => run_index(ctx, it, expr, generated, ahead).await,
        _ => {
            // Anything else may read or change what the queued writes change.
            if let Some(barrier) = ahead.defer
                && let Err(e) = barrier()
            {
                return Run::Done(Err(Box::new((e, expr.to_string(), it.args.id.clone(), None))));
            }
            Run::Done(run_other(ctx, it, expr).await)
        }
    }
}

async fn run_index(ctx: &Ctx<'_>, it: &Item, expr: &str, generated: Option<String>, ahead: document::Ahead<'_>) -> Run {
    let fail = |e: EsError, index: &str, id: Option<String>| Run::Done(Err(Box::new((e, index.to_string(), id, None))));
    let mut args = it.args.clone();
    let auto_id = args.id.is_none();
    if let Some(e) = crate::xpack::streams::check_item(ctx, expr, args.pipeline.as_deref()) {
        return fail(e, expr, args.id.clone());
    }
    if it.action == Action::Index
        && !args.create
        && let Some(e) = crate::opensearch::append_only_violation(&ctx.state(), expr, "INDEX", args.id.as_deref())
    {
        return fail(e, expr, args.id.clone());
    }
    if auto_id {
        // Auto ids are unique, so `index` behaves as `create` without forcing it: time
        // series ids are generated from the document and an `index` overwrites.
        args.id = Some(generated.unwrap_or_else(crate::meta::names::time_based_id));
    }
    let id = args.id.clone();
    if id.as_deref() == Some("") {
        // Bulk items fail this check while being routed, once their target resolved.
        if let Err(e) = write::resolve_target(ctx.cluster, expr, &args, ctx.now_ms).await {
            return fail(e, expr, id);
        }
        return fail(EsError::illegal_argument("if _id is specified it must not be empty"), expr, id);
    }
    let errs = write::validate_args(&args, it.action);
    if !errs.is_empty() {
        return fail(EsError::action_request_validation(&errs), expr, id);
    }
    match document::index_one_ahead(ctx, expr, args, it.data.clone(), auto_id, Some(ahead)).await {
        Ok(document::Indexed::Ready(w)) => Run::Ready(w),
        Ok(document::Indexed::Done(o)) => Run::Done(index_result(ctx, expr, auto_id, id, Ok(o))),
        Err(e) => Run::Done(index_result(ctx, expr, auto_id, id, Err(e))),
    }
}

/// Runs a delete or update item.
async fn run_other(ctx: &Ctx<'_>, it: &Item, expr: &str) -> ItemResult {
    let fail = |e: EsError, index: &str, id: Option<String>| Err(Box::new((e, index.to_string(), id, None)));
    match it.action {
        Action::Delete => {
            let args = it.args.clone();
            let id = args.id.clone().unwrap_or_default();
            if let Some(e) = crate::opensearch::append_only_violation(&ctx.state(), expr, "DELETE", Some(&id)) {
                return fail(e, expr, Some(id));
            }
            let errs = write::validate_args(&args, Action::Delete);
            if !errs.is_empty() {
                return fail(EsError::action_request_validation(&errs), expr, Some(id));
            }
            // Data streams are append-only: deletes go to their backing indices.
            if ctx.state().metadata.data_streams.contains_key(expr) {
                return fail(EsError::illegal_argument("only write ops with an op_type of create are allowed in data streams"), expr, Some(id));
            }
            let r = async {
                let target = write::resolve_delete_target(ctx.cluster, expr, &args, ctx.now_ms).await?;
                let routing = write::effective_routing(&target, args.routing.as_deref(), &id)?;
                write::check_routing(&target.index, &id, routing.as_deref())?;
                write::apply_delete(ctx.cluster, &target.index, &id, routing.as_deref(), &args)
            }
            .await;
            match r {
                Ok(mut o) => {
                    let (uuid, shard) = (std::mem::take(&mut o.uuid), o.shard);
                    Ok((ItemBody::Write(o), uuid, shard, true))
                }
                Err(e) => {
                    let idx = target_name(&e, expr);
                    fail(e, &idx, Some(id))
                }
            }
        }
        // Update (index and create items go through `run_index`).
        _ => {
            let id = it.args.id.clone().unwrap_or_default();
            if let Some(e) = crate::opensearch::append_only_violation(&ctx.state(), expr, "UPDATE", Some(&id)) {
                return fail(e, expr, Some(id));
            }
            let body = match crate::json::parse(&it.data) {
                Ok(Some(v)) => v,
                Ok(None) => Value::Obj(Map::new()),
                Err(e) => return fail(e.into(), expr, Some(id)),
            };
            let mut ub = match UpdateBody::parse(&body, Some(&it.data)) {
                Ok(b) => b,
                Err(e) => return fail(e, expr, Some(id)),
            };
            if ub.source.is_none() {
                ub.source = it.source.clone();
            }
            let errs = ub.validate(&it.args, it.retry_on_conflict);
            if !errs.is_empty() {
                return fail(EsError::action_request_validation(&errs), expr, Some(id));
            }
            match update::update_one(ctx, expr, &id, &it.args, &ub, it.retry_on_conflict).await {
                Ok(o) => {
                    let v = match update::render(&o, ub.source.as_ref()) {
                        Ok(v) => v,
                        Err(e) => return fail(e, expr, Some(id)),
                    };
                    let mut m = match v {
                        Value::Obj(m) => m,
                        _ => Map::new(),
                    };
                    let status = o.write.status();
                    let pos = m.get_index_of("get").unwrap_or(m.len());
                    m.shift_insert(pos, "status".into(), Value::from(status as i64));
                    let ok = o.write.result != "noop";
                    Ok((ItemBody::Tree(Value::Obj(m)), o.write.uuid, o.write.shard, ok))
                }
                Err(e) => {
                    let idx = target_name(&e, expr);
                    fail(e, &idx, Some(id))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::write::write_json;

    /// The item as the handler built it before: `write_into`, `status`, `forced_refresh` after
    /// `result`, under the action name.
    fn tree_item(o: &write::WriteOutcome, action: &str, forced: bool) -> Vec<u8> {
        let mut b = Map::new();
        o.write_into(&mut b);
        b.insert("status".into(), Value::from(o.status() as i64));
        if forced {
            insert_after(&mut b, "result", "forced_refresh", Value::Bool(true));
        }
        let mut m = Map::new();
        m.insert(action.into(), Value::Obj(b));
        let mut out = Vec::new();
        write_json(&mut out, &Value::Obj(m), false);
        out
    }

    #[test]
    fn direct_bulk_items_match_the_tree_rendering() {
        let base = write::WriteOutcome {
            index: "idx".into(),
            uuid: "u".into(),
            id: "1".into(),
            shard: 0,
            version: 1,
            result: "created",
            seq_no: 0,
            primary_term: 1,
            total: 2,
            forced_refresh: false,
            failure_store: None,
            executed_pipelines: None,
        };
        let mut cases = vec![base.clone()];
        for result in ["updated", "deleted", "not_found", "noop"] {
            cases.push(write::WriteOutcome { result, version: 7, seq_no: 41, primary_term: 3, ..base.clone() });
        }
        // Unassigned and dropped sequence numbers.
        cases.push(write::WriteOutcome { result: "noop", seq_no: -2, ..base.clone() });
        cases.push(write::WriteOutcome { result: "created", seq_no: -2, primary_term: 0, ..base.clone() });
        cases.push(write::WriteOutcome { failure_store: Some("used"), ..base.clone() });
        cases.push(write::WriteOutcome { forced_refresh: true, ..base.clone() });
        cases.push(write::WriteOutcome { index: "ü\"\\\n\u{1}x".into(), id: "\u{7f}\u{2028}é/\t".into(), version: i64::MAX, seq_no: i64::MAX, primary_term: i64::MAX, total: u32::MAX, ..base.clone() });
        cases.push(write::WriteOutcome { id: String::new(), version: -1, ..base.clone() });
        for o in &cases {
            for action in ["index", "create", "delete"] {
                for forced in [false, true] {
                    let mut direct = Vec::new();
                    o.write_bulk_item(&mut direct, action, forced);
                    assert_eq!(String::from_utf8(direct).unwrap(), String::from_utf8(tree_item(o, action, forced)).unwrap(), "{o:?} {action} {forced}");
                }
            }
        }
    }

    /// A raw items array reads back (pretty output, other formats, `filter_path`) as the tree
    /// it replaces.
    #[test]
    fn raw_items_materialize_to_the_tree() {
        let o = write::WriteOutcome {
            index: "i".into(),
            uuid: "u".into(),
            id: "a\"b".into(),
            shard: 0,
            version: 2,
            result: "updated",
            seq_no: 5,
            primary_term: 1,
            total: 1,
            forced_refresh: false,
            failure_store: None,
            executed_pipelines: None,
        };
        let mut b = crate::json::raw::buffer(0);
        b.push(b'[');
        o.write_bulk_item(&mut b, "index", false);
        b.push(b',');
        o.write_bulk_item(&mut b, "delete", true);
        b.push(b']');
        let mut v = crate::json::raw::from_buffer(b);
        let mut compact = Vec::new();
        write_json(&mut compact, &v, false);
        crate::json::raw::materialize(&mut v);
        let tree = crate::json::parse(&compact).unwrap().unwrap();
        assert_eq!(v, tree);
        let Value::Arr(a) = &v else { panic!() };
        assert_eq!(a.len(), 2);
        let mut t = Vec::new();
        write_json(&mut t, &v, false);
        assert_eq!(t, compact);
        assert_eq!(compact, [b"[".to_vec(), tree_item(&o, "index", false), b",".to_vec(), tree_item(&o, "delete", true), b"]".to_vec()].concat());
    }
}
