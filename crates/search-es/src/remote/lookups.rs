//! The documents a search's queries name, read on the coordinating cluster before a linked
//! remote searches.
//!
//! A terms lookup, a `percolate` of a stored document and an `indexed_shape` name a document
//! by index and id. Elasticsearch rewrites them where the request arrived
//! (`TermsQueryBuilder.doRewrite`, `PercolateQueryBuilder.doRewrite`,
//! `AbstractGeometryQueryBuilder.doRewrite`: a get as the user, on the coordinating node), so
//! the document is this cluster's, read under the request's reader's document and field level
//! security here, and a remote is sent the values. Sent as written, a remote would resolve the
//! name against its own indices: another cluster's document (review 7 of #2796, L1; checked
//! against two linked Elasticsearch 9.5.5 nodes).
//!
//! On the Elasticsearch dialect only: what OpenSearch's coordinating node sends wasn't
//! checked, so there a remote's part stays the client's body.

use crate::error::{EsError, EsResult};
use crate::json::Value;
use crate::rest::Ctx;
use crate::search::query::Reader;

/// Keys whose values are a client's data, never a query: a document to percolate, a script's
/// parameters, `more_like_this` items. Nothing under them is rewritten.
const DATA: &[&str] = &["document", "documents", "params", "like", "unlike", "doc"];

/// How deep the walk goes (wrapped queries included); past it the body is refused, as a
/// query nested that deep is by its parser.
const MAX_DEPTH: usize = 1000;

/// `body` as a remote's part runs it: with the documents its queries name read here as the
/// request's reader. `None` when nothing in it names one (the body goes as it is).
pub(crate) fn resolved(ctx: &Ctx, body: Option<&Value>) -> EsResult<Option<Value>> {
    let Some(body) = body else { return Ok(None) };
    if ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch || !names_one(body) {
        return Ok(None);
    }
    let st = ctx.state();
    let reads = Reads { ctx, st: &st, reader: Reader::of(crate::xpack::security::dls::ReadSecurity::of(ctx)) };
    let mut out = body.clone();
    reads.walk(&mut out, 0)?;
    Ok(Some(out))
}

/// Whether the body may name a document: a cheap test before it is cloned.
fn names_one(body: &Value) -> bool {
    crate::query::reads::document_reads(body).into_iter().any(|r| {
        use crate::query::reads::DocumentRead as R;
        matches!(r, R::TermsLookup | R::IndexedShape | R::Percolate { indexed: true } | R::Opaque)
    })
}

struct Reads<'a, 'c> {
    ctx: &'a Ctx<'c>,
    st: &'a crate::meta::ClusterState,
    reader: Reader,
}

impl Reads<'_, '_> {
    /// The `_source` of document `id` of `index`, as the reader's get by id answers it
    /// (`None`: missing, or hidden from the reader); an index that doesn't exist here is
    /// Elasticsearch's 404.
    fn source(&self, index: &str, id: &str, routing: Option<&str>) -> EsResult<Option<(i64, Option<Value>)>> {
        let names = crate::meta::resolve::resolve(self.st, &[index.to_string()], &crate::meta::resolve::IndicesOptions::STRICT_EXPAND_OPEN, self.ctx.now_ms)?;
        let Some(idx) = names.first().and_then(|n| self.st.metadata.indices.get(n)).cloned() else { return Err(EsError::index_not_found(index)) };
        crate::search::lookup_source_as(self.ctx.cluster, self.st, self.ctx.now_ms, &self.reader, crate::search::LOOKUP_GET, Some(index), &idx, id, routing)
    }

    fn walk(&self, v: &mut Value, depth: usize) -> EsResult<()> {
        if depth > MAX_DEPTH {
            return Err(EsError::illegal_argument("the request's queries nest too deep to read the documents they name"));
        }
        match v {
            Value::Arr(a) => a.iter_mut().try_for_each(|x| self.walk(x, depth + 1)),
            Value::Obj(m) => {
                // A `wrapper`'s query is rewritten as the query it holds.
                if let Some(inner) = m.get("wrapper").filter(|_| m.len() == 1).and_then(wrapped) {
                    let mut inner = inner;
                    self.walk(&mut inner, depth + 1)?;
                    *v = inner;
                    return Ok(());
                }
                for (k, c) in m.iter_mut() {
                    match k.as_str() {
                        k if DATA.contains(&k) => {}
                        "terms" => {
                            self.terms(c)?;
                            self.walk(c, depth + 1)?;
                        }
                        "geo_shape" | "shape" => {
                            self.shape(c)?;
                            self.walk(c, depth + 1)?;
                        }
                        "percolate" => self.percolate(c)?,
                        _ => self.walk(c, depth + 1)?,
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `terms` with a lookup (`{"<field>": {"index", "id", "path"}}`): the field's values.
    fn terms(&self, c: &mut Value) -> EsResult<()> {
        let Value::Obj(m) = c else { return Ok(()) };
        for (_, lookup) in m.iter_mut() {
            let text = |k: &str| lookup.get(k).filter(|x| !x.is_null()).map(Value::to_es_string);
            let (Some(index), Some(id), Some(path)) = (text("index"), text("id"), text("path")) else { continue };
            let mut values = Vec::new();
            if let Some((_, Some(Value::Obj(src)))) = self.source(&index, &id, text("routing").as_deref())? {
                let mut found = Vec::new();
                crate::engine::source::extract_values(&src, &path, &mut found);
                values = found.into_iter().filter(|x| !x.is_null()).cloned().collect();
            }
            *lookup = Value::Arr(values);
        }
        Ok(())
    }

    /// `geo_shape` or `shape` with an `indexed_shape`: the geometry at its path.
    fn shape(&self, c: &mut Value) -> EsResult<()> {
        let Value::Obj(m) = c else { return Ok(()) };
        for (_, field) in m.iter_mut() {
            let Value::Obj(f) = field else { continue };
            let Some(named) = f.get("indexed_shape").filter(|x| x.as_object().is_some()).cloned() else { continue };
            let text = |k: &str| named.get(k).filter(|x| !x.is_null()).map(Value::to_es_string);
            let Some(id) = text("id") else { continue };
            let index = text("index").unwrap_or_else(|| "shapes".into());
            let path = text("path").unwrap_or_else(|| "shape".into());
            let Some((_, src)) = self.source(&index, &id, text("routing").as_deref())? else { return Err(EsError::resource_not_found(format!("Shape with ID [{id}] not found"))) };
            let Some(Value::Obj(src)) = src else { return Err(EsError::illegal_state("no source")) };
            let mut found = Vec::new();
            crate::engine::source::extract_values(&src, &path, &mut found);
            let geometry = found.first().map(|g| (*g).clone()).ok_or_else(|| EsError::illegal_state(format!("Shape with name [{id}] found but missing {path} field")))?;
            let at = f.get_index_of("indexed_shape").unwrap_or(0);
            f.shift_remove("indexed_shape");
            f.shift_insert(at, "shape".into(), geometry);
        }
        Ok(())
    }

    /// `percolate` of a stored document (`index`, `id`): the document.
    fn percolate(&self, c: &mut Value) -> EsResult<()> {
        let Value::Obj(p) = c else { return Ok(()) };
        let text = |k: &str| p.get(k).filter(|x| !x.is_null()).map(Value::to_es_string);
        if p.contains_key("document") || p.contains_key("documents") {
            return Ok(());
        }
        let Some(id) = text("id") else { return Ok(()) };
        let index = text("index").unwrap_or_default();
        let missing = || EsError::resource_not_found(format!("indexed document [{index}/{id}] couldn't be found"));
        let (version, src) = self.source(&index, &id, text("routing").as_deref())?.ok_or_else(missing)?;
        if let Some(wanted) = p.get("version").and_then(Value::as_i64).filter(|w| *w != version) {
            return Err(EsError::new(409, "version_conflict_engine_exception", format!("[{id}]: version conflict, current version [{version}] is different than the one provided [{wanted}]")));
        }
        let document = src.ok_or_else(missing)?;
        for k in ["index", "id", "routing", "preference", "version"] {
            p.shift_remove(k);
        }
        p.insert("document".into(), document);
        Ok(())
    }
}

/// A `wrapper`'s query, decoded as [`crate::query::reads`] reads it.
fn wrapped(c: &Value) -> Option<Value> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(c.get("query")?.as_str()?.as_bytes()).ok()?;
    crate::json::parse(&bytes).ok().flatten().filter(|v: &Value| matches!(v, Value::Obj(_)))
}
