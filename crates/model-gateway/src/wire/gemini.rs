//! Google's Gemini `generateContent` / `streamGenerateContent`: what Code Assist's `v1internal`
//! API carries inside its envelope (`{model, project, request}` up, `{response}` down; the
//! envelope is the provider's, `subscription::providers`). Only an upstream speaks it: no client
//! sends Gemini, so this module encodes requests and decodes responses and streams.
//!
//! Ports CLIProxyAPI's `internal/translator/gemini/claude/gemini_claude_request.go` (system
//! instruction, `functionCall`/`functionResponse` parts with the call's id and name, tools as
//! `functionDeclarations` with `parametersJsonSchema`, tool choice as `functionCallingConfig`,
//! thinking as `thinkingConfig`, `skip_thought_signature_validator` on a call no signature came
//! with), `gemini_claude_response.go` (finish reasons, `usageMetadata`, thought parts) and the
//! Gemini CLI plugin's `internal/compat/schema.go` (the JSON Schema keywords Gemini refuses;
//! `github.com/router-for-me/CLIProxyAPIPlugins/geminicli`, MIT).
//!
//! A part's `thoughtSignature` is kept as [`Sig::Gemini`]: on a thought part's thinking block,
//! else on an empty thinking block (a carrier) next to the part it came with, so a client of any
//! API hands it back in the field it already round-trips and the next turn puts it back on its
//! part.

use super::WireError;
use super::ir::*;
use super::sse::Event;
use crate::Usage;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// What Gemini takes on a function call whose own signature is unknown (a call another
/// provider made, or one from before a failover): Google's documented way past the check.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

fn invalid(msg: impl Into<String>) -> WireError {
    WireError::Invalid(msg.into())
}

/// The Gemini answer inside Code Assist's envelope (`{"response": …}`), or the body itself.
fn unwrap(v: &Value) -> &Value {
    match v.get("response") {
        Some(r) if r.is_object() => r,
        _ => v,
    }
}

// ---------------------------------------------------------------------------------------------
// Requests.

/// JSON Schema keywords Gemini's `parametersJsonSchema` refuses (the plugin's
/// `removeUnsupportedSchemaKeywords`).
const DROPPED: &[&str] = &[
    "$schema", "$defs", "definitions", "$ref", "$id", "$comment", "additionalProperties", "propertyNames", "patternProperties", "minLength", "maxLength",
    "exclusiveMinimum", "exclusiveMaximum", "pattern", "minItems", "maxItems", "uniqueItems", "format", "default", "examples", "nullable", "title",
    "enumDescriptions", "enumTitles", "prefill", "deprecated",
];

/// A tool's schema as Gemini takes it: `const` as a one-value `enum`, enum values as strings, a
/// type list as its first non-null type, refused keywords dropped, `required` only naming
/// properties that are there.
pub(crate) fn clean_schema(v: &Value) -> Value {
    clean(v, 0)
}

fn clean(v: &Value, depth: usize) -> Value {
    let Value::Object(o) = v else { return v.clone() };
    if depth > 64 {
        return json!({});
    }
    let mut out = Map::new();
    for (k, val) in o {
        if DROPPED.contains(&k.as_str()) || k.starts_with("x-") {
            continue;
        }
        let cleaned = match k.as_str() {
            "properties" => match val {
                Value::Object(props) => Value::Object(props.iter().map(|(name, s)| (name.clone(), clean(s, depth + 1))).collect()),
                other => other.clone(),
            },
            "items" | "not" => clean(val, depth + 1),
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => match val {
                Value::Array(a) => Value::Array(a.iter().map(|s| clean(s, depth + 1)).collect()),
                other => other.clone(),
            },
            "const" => continue,
            "type" => match val {
                Value::Array(types) => {
                    let first = types.iter().filter_map(Value::as_str).find(|t| *t != "null").unwrap_or("string");
                    json!(first)
                }
                other => other.clone(),
            },
            _ => val.clone(),
        };
        out.insert(k.clone(), cleaned);
    }
    if let Some(c) = o.get("const")
        && !out.contains_key("enum")
    {
        out.insert("enum".into(), json!([c]));
    }
    if let Some(Value::Array(values)) = out.get("enum").cloned() {
        let strings: Vec<Value> = values.iter().map(|e| Value::String(e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string()))).collect();
        out.insert("enum".into(), Value::Array(strings));
        out.insert("type".into(), json!("string"));
    }
    if let Some(Value::Array(req)) = out.get("required").cloned() {
        let props = out.get("properties").and_then(Value::as_object);
        let kept: Vec<Value> = req.into_iter().filter(|r| r.as_str().is_some_and(|n| props.is_some_and(|p| p.contains_key(n)))).collect();
        if kept.is_empty() {
            out.remove("required");
        } else {
            out.insert("required".into(), Value::Array(kept));
        }
    }
    Value::Object(out)
}

fn inline(media_type: &str, data: &str) -> Value {
    json!({ "inlineData": { "mimeType": media_type, "data": data } })
}

/// A content block as Gemini parts (an image or file by URL can't be inlined: it's named in text).
fn media_part(b: &Block) -> Option<Value> {
    match b {
        Block::Image(Source::Base64 { media_type, data }) | Block::File { source: Source::Base64 { media_type, data }, .. } => Some(inline(media_type, data)),
        Block::Image(Source::Url(u)) => Some(json!({ "text": format!("[image: {u}]") })),
        Block::File { source: Source::Url(u), .. } => Some(json!({ "text": format!("[file: {u}]") })),
        _ => None,
    }
}

/// A tool result's response object: its text as JSON when it is JSON, else as text.
fn result_value(content: &[Block]) -> Value {
    let text = joined_text(content);
    match serde_json::from_str::<Value>(&text) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
        _ => Value::String(text),
    }
}

/// Puts a signature on `part` (unless it has its own).
fn sign(part: &mut Value, sig: String) {
    if let Some(o) = part.as_object_mut() {
        o.entry("thoughtSignature").or_insert(Value::String(sig));
    }
}

/// A model turn's parts, its signatures back on the parts they came with.
fn model_parts(content: &[Block]) -> Vec<Value> {
    let mut parts: Vec<Value> = Vec::new();
    let mut pending: Option<String> = None;
    for b in content {
        let mut part = match b {
            Block::Text(t) if !t.is_empty() => json!({ "text": t }),
            Block::ToolUse(u) => {
                let mut fc = json!({ "name": u.name, "args": args_object(&u.input) });
                if !u.id.is_empty() {
                    fc["id"] = json!(u.id);
                }
                json!({ "functionCall": fc, "thoughtSignature": pending.take().unwrap_or_else(|| SKIP_SIGNATURE.to_string()) })
            }
            Block::Thinking { text, sig: Sig::Gemini(s) } if text.is_empty() => {
                // A carrier: the next part's signature. One already waiting was the last part's.
                if let Some(prev) = pending.replace(s.clone())
                    && let Some(last) = parts.last_mut()
                {
                    sign(last, prev);
                }
                continue;
            }
            Block::Thinking { text, sig: Sig::Gemini(s) } => json!({ "text": text, "thought": true, "thoughtSignature": s }),
            // Another provider's reasoning means nothing to Gemini.
            Block::Thinking { .. } => continue,
            b => match media_part(b) {
                Some(p) => p,
                None => continue,
            },
        };
        if let Some(s) = pending.take() {
            sign(&mut part, s);
        }
        parts.push(part);
    }
    if let Some(s) = pending {
        match parts.last_mut() {
            Some(last) if last.get("thoughtSignature").is_none() => sign(last, s),
            _ => parts.push(json!({ "text": "", "thoughtSignature": s })),
        }
    }
    parts
}

fn user_parts(content: &[Block], names: &HashMap<String, String>) -> Vec<Value> {
    let mut results = Vec::new();
    let mut parts = Vec::new();
    for b in content {
        match b {
            Block::ToolResult { id, content, is_error } => {
                let name = names.get(id).cloned().unwrap_or_else(|| id.clone());
                let key = if *is_error { "error" } else { "result" };
                let mut fr = json!({ "name": name, "response": { key: result_value(content) } });
                if !id.is_empty() {
                    fr["id"] = json!(id);
                }
                results.push(json!({ "functionResponse": fr }));
                // A function response carries text only: its images follow it.
                results.extend(content.iter().filter(|b| matches!(b, Block::Image(_))).filter_map(media_part));
            }
            Block::Text(t) if !t.is_empty() => parts.push(json!({ "text": t })),
            b => parts.extend(media_part(b)),
        }
    }
    // Function responses first, answering the model's calls in the turn before.
    results.extend(parts);
    results
}

/// A Gemini 2.x model (thinking by budget; 3 and later by level).
fn budget_model(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    m.starts_with("gemini-2") || m.starts_with("gemini-1")
}

fn level(e: Effort) -> &'static str {
    match e {
        Effort::Minimal => "minimal",
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High | Effort::XHigh | Effort::Max => "high",
    }
}

/// `req` as a `generateContent` body for `model` (tools already flat). The model itself goes in
/// the envelope, not here.
pub(crate) fn encode_request(req: &Request, model: &str) -> Value {
    let mut out = Map::new();
    if !req.system.is_empty() {
        out.insert("systemInstruction".into(), json!({ "role": "user", "parts": [{ "text": req.system.join("\n\n") }] }));
    }
    let mut names: HashMap<String, String> = HashMap::new();
    let mut contents: Vec<Value> = Vec::new();
    for m in &req.messages {
        let (role, parts) = match m.role {
            Role::Assistant => {
                for b in &m.content {
                    if let Block::ToolUse(u) = b {
                        names.insert(u.id.clone(), u.name.clone());
                    }
                }
                ("model", model_parts(&m.content))
            }
            Role::User => ("user", user_parts(&m.content, &names)),
        };
        if parts.is_empty() {
            continue;
        }
        // Turns alternate: one of the same role as the last joins it.
        match contents.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(a) = last["parts"].as_array_mut() {
                    a.extend(parts);
                }
            }
            _ => contents.push(json!({ "role": role, "parts": parts })),
        }
    }
    out.insert("contents".into(), Value::Array(contents));
    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let schema = if t.parameters.is_object() { clean_schema(&t.parameters) } else { json!({ "type": "object", "properties": {} }) };
                let mut d = json!({ "name": t.name, "parametersJsonSchema": schema });
                if let Some(desc) = &t.description {
                    d["description"] = json!(desc);
                }
                d
            })
            .collect();
        out.insert("tools".into(), json!([{ "functionDeclarations": decls }]));
        if let Some(tc) = &req.tool_choice {
            let config = match tc {
                ToolChoice::Auto => json!({ "mode": "AUTO" }),
                ToolChoice::None => json!({ "mode": "NONE" }),
                ToolChoice::Required => json!({ "mode": "ANY" }),
                ToolChoice::Tool { name, .. } => json!({ "mode": "ANY", "allowedFunctionNames": [name] }),
            };
            out.insert("toolConfig".into(), json!({ "functionCallingConfig": config }));
        }
    }
    let mut generation = Map::new();
    if let Some(n) = req.max_tokens {
        generation.insert("maxOutputTokens".into(), json!(n));
    }
    if let Some(t) = req.temperature {
        generation.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        generation.insert("topP".into(), json!(p));
    }
    if !req.stop.is_empty() {
        generation.insert("stopSequences".into(), json!(req.stop.iter().take(5).collect::<Vec<_>>()));
    }
    if let Some(Reasoning::On { effort, budget }) = &req.reasoning {
        let mut t = Map::new();
        t.insert("includeThoughts".into(), json!(true));
        if budget_model(model) {
            if let Some(b) = budget.or_else(|| effort.map(Effort::budget)) {
                t.insert("thinkingBudget".into(), json!(b));
            }
        } else if let Some(e) = effort.or_else(|| budget.map(Effort::from_budget)) {
            t.insert("thinkingLevel".into(), json!(level(e)));
        }
        generation.insert("thinkingConfig".into(), Value::Object(t));
    }
    match &req.format {
        Some(Format::JsonObject) => {
            generation.insert("responseMimeType".into(), json!("application/json"));
        }
        Some(Format::JsonSchema { schema, .. }) => {
            generation.insert("responseMimeType".into(), json!("application/json"));
            generation.insert("responseJsonSchema".into(), schema.clone());
        }
        None => {}
    }
    if !generation.is_empty() {
        out.insert("generationConfig".into(), Value::Object(generation));
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------------
// Whole responses.

fn stop_from(reason: Option<&str>, tools: bool) -> Stop {
    match reason {
        Some("MAX_TOKENS") => Stop::MaxTokens,
        Some("SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "SPII" | "BLOCKLIST" | "IMAGE_SAFETY" | "LANGUAGE") => Stop::Refusal,
        _ if tools => Stop::ToolUse,
        _ => Stop::EndTurn,
    }
}

pub(crate) fn usage_of(body: &Value) -> Usage {
    let Some(u) = unwrap(body).get("usageMetadata") else { return Usage::default() };
    let num = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let cached = num("cachedContentTokenCount");
    Usage { input: num("promptTokenCount").saturating_sub(cached), output: num("candidatesTokenCount") + num("thoughtsTokenCount"), cache_read: cached, cache_write: 0 }
}

fn error_of(v: &Value) -> Option<WireError> {
    let e = v.get("error")?;
    Some(invalid(str_at(e, "message").unwrap_or("upstream error").to_string()))
}

fn call_of(fc: &Value) -> ToolUse {
    ToolUse {
        id: str_at(fc, "id").filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| new_id("call_")),
        name: str_at(fc, "name").unwrap_or("").to_string(),
        namespace: None,
        custom: false,
        input: fc.get("args").filter(|a| a.is_object()).map(Value::to_string).unwrap_or_else(|| "{}".into()),
    }
}

pub(crate) fn decode_response(body: &Value) -> Result<Response, WireError> {
    if let Some(e) = error_of(body) {
        return Err(e);
    }
    let v = unwrap(body);
    let candidate = v.get("candidates").and_then(|c| c.get(0));
    let mut content = Vec::new();
    let mut tools = false;
    for p in candidate.and_then(|c| c.pointer("/content/parts")).and_then(Value::as_array).into_iter().flatten() {
        let sig = str_at(p, "thoughtSignature").filter(|s| !s.is_empty()).map(|s| Sig::Gemini(s.to_string()));
        if p.get("thought").and_then(Value::as_bool) == Some(true) {
            content.push(Block::Thinking { text: str_at(p, "text").unwrap_or("").to_string(), sig: sig.unwrap_or(Sig::None) });
            continue;
        }
        if let Some(s) = sig {
            content.push(Block::Thinking { text: String::new(), sig: s });
        }
        if let Some(fc) = p.get("functionCall") {
            tools = true;
            content.push(Block::ToolUse(call_of(fc)));
        } else if let Some(t) = str_at(p, "text").filter(|t| !t.is_empty()) {
            content.push(Block::Text(t.to_string()));
        }
    }
    let mut stop = stop_from(candidate.and_then(|c| str_at(c, "finishReason")), tools);
    if candidate.is_none()
        && let Some(reason) = v.pointer("/promptFeedback/blockReason").and_then(Value::as_str)
    {
        content.push(Block::Text(format!("The prompt was blocked: {reason}")));
        stop = Stop::Refusal;
    }
    Ok(Response { id: str_at(v, "responseId").map(str::to_string), content, stop, usage: usage_of(v) })
}

// ---------------------------------------------------------------------------------------------
// Streams.

/// A Gemini stream's chunks (`alt=sse`), as [`Ev`]s. Function calls come whole in one part.
#[derive(Default)]
pub(crate) struct Decoder {
    started: bool,
    stopped: bool,
    next: usize,
    /// The open block and whether it's thinking.
    live: Option<(usize, bool)>,
    tools: bool,
    finish: Option<String>,
}

impl Decoder {
    fn close(&mut self, out: &mut Vec<Ev>) {
        if let Some((i, _)) = self.live.take() {
            out.push(Ev::Close { index: i });
        }
    }

    fn open(&mut self, kind: Kind, out: &mut Vec<Ev>) -> Result<usize, WireError> {
        self.close(out);
        if self.next >= MAX_BLOCKS {
            return Err(WireError::TooLarge("an upstream stream opened too many blocks".into()));
        }
        let i = self.next;
        self.next += 1;
        out.push(Ev::Open { index: i, kind });
        Ok(i)
    }

    fn text(&mut self, thinking: bool, text: &str, out: &mut Vec<Ev>) -> Result<(), WireError> {
        let i = match self.live {
            Some((i, t)) if t == thinking => i,
            _ => {
                let i = self.open(if thinking { Kind::Thinking } else { Kind::Text }, out)?;
                self.live = Some((i, thinking));
                i
            }
        };
        if !text.is_empty() {
            out.push(Ev::Delta { index: i, text: text.to_string() });
        }
        Ok(())
    }

    /// A signature on a part that isn't the live thinking block's: an empty thinking block of its
    /// own.
    fn carrier(&mut self, sig: String, out: &mut Vec<Ev>) -> Result<(), WireError> {
        let i = self.open(Kind::Thinking, out)?;
        out.push(Ev::Sig { index: i, sig: Sig::Gemini(sig) });
        out.push(Ev::Close { index: i });
        Ok(())
    }

    pub fn push(&mut self, e: &Event) -> Result<Vec<Ev>, WireError> {
        let mut out = Vec::new();
        if e.data.trim() == "[DONE]" {
            out.extend(self.finish());
            return Ok(out);
        }
        if self.stopped {
            return Ok(out);
        }
        let body: Value = serde_json::from_str(&e.data).map_err(|err| invalid(format!("upstream chunk: {err}")))?;
        if let Some(err) = body.get("error") {
            self.stopped = true;
            let kind = match str_at(err, "status") {
                Some("RESOURCE_EXHAUSTED") => "rate_limit_error",
                Some("UNAVAILABLE" | "INTERNAL") => "overloaded_error",
                _ => "api_error",
            };
            out.push(Ev::Error { kind: kind.into(), message: str_at(err, "message").unwrap_or("upstream error").to_string() });
            return Ok(out);
        }
        let v = unwrap(&body);
        if !self.started {
            self.started = true;
            out.push(Ev::Start { id: str_at(v, "responseId").map(str::to_string) });
        }
        let candidate = v.get("candidates").and_then(|c| c.get(0));
        for p in candidate.and_then(|c| c.pointer("/content/parts")).and_then(Value::as_array).into_iter().flatten() {
            let sig = str_at(p, "thoughtSignature").filter(|s| !s.is_empty()).map(str::to_string);
            if p.get("thought").and_then(Value::as_bool) == Some(true) {
                self.text(true, str_at(p, "text").unwrap_or(""), &mut out)?;
                if let (Some(s), Some((i, true))) = (sig, self.live) {
                    out.push(Ev::Sig { index: i, sig: Sig::Gemini(s) });
                }
            } else if let Some(fc) = p.get("functionCall") {
                if let Some(s) = sig {
                    self.carrier(s, &mut out)?;
                }
                let u = call_of(fc);
                let i = self.open(Kind::Tool { id: u.id, name: u.name, namespace: None, custom: false }, &mut out)?;
                out.push(Ev::Delta { index: i, text: u.input });
                out.push(Ev::Close { index: i });
                self.tools = true;
            } else {
                let t = str_at(p, "text").unwrap_or("");
                if !t.is_empty() {
                    self.text(false, t, &mut out)?;
                }
                if let Some(s) = sig {
                    self.carrier(s, &mut out)?;
                }
            }
        }
        if let Some(f) = candidate.and_then(|c| str_at(c, "finishReason")) {
            self.finish = Some(f.to_string());
        }
        if v.get("usageMetadata").is_some() {
            out.push(Ev::Usage(usage_of(v)));
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Vec<Ev> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        self.stopped = true;
        if !self.started {
            out.push(Ev::Error { kind: "api_error".into(), message: "the upstream's stream ended before it started".into() });
            return out;
        }
        self.close(&mut out);
        match self.finish.as_deref() {
            None => out.push(Ev::Error { kind: "api_error".into(), message: "the upstream's stream ended before it finished".into() }),
            f => out.push(Ev::Stop(stop_from(f, self.tools))),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_lose_what_gemini_refuses() {
        let s = json!({
            "$schema": "x", "type": "object", "additionalProperties": false,
            "properties": { "mode": { "const": "a" }, "n": { "type": ["integer", "null"], "minimum": 1 }, "pattern": { "type": "string", "pattern": "^a" } },
            "required": ["mode", "gone"],
        });
        assert_eq!(
            clean_schema(&s),
            json!({ "type": "object", "properties": { "mode": { "enum": ["a"], "type": "string" }, "n": { "type": "integer", "minimum": 1 }, "pattern": { "type": "string" } }, "required": ["mode"] })
        );
    }

    #[test]
    fn signatures_go_back_on_their_parts() {
        let content = vec![
            Block::Thinking { text: "plan".into(), sig: Sig::Gemini("s0".into()) },
            Block::Text("hi".into()),
            Block::Thinking { text: String::new(), sig: Sig::Gemini("s1".into()) },
            Block::ToolUse(ToolUse { id: "c1".into(), name: "f".into(), namespace: None, custom: false, input: "{}".into() }),
            Block::ToolUse(ToolUse { id: "c2".into(), name: "g".into(), namespace: None, custom: false, input: "{}".into() }),
            Block::Thinking { text: String::new(), sig: Sig::Anthropic("other".into()) },
        ];
        let parts = model_parts(&content);
        assert_eq!(parts[0], json!({ "text": "plan", "thought": true, "thoughtSignature": "s0" }));
        assert_eq!(parts[1], json!({ "text": "hi" }));
        assert_eq!(parts[2]["thoughtSignature"], "s1");
        assert_eq!(parts[3]["thoughtSignature"], SKIP_SIGNATURE);
        assert_eq!(parts.len(), 4);
        // A signature at the end of a turn was the last part's.
        let end = model_parts(&[Block::Text("done".into()), Block::Thinking { text: String::new(), sig: Sig::Gemini("s2".into()) }]);
        assert_eq!(end, vec![json!({ "text": "done", "thoughtSignature": "s2" })]);
    }
}
