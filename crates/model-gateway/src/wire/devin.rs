//! Devin's `GetChatMessage` (Codeium's Connect-RPC API, protobuf over `application/connect+proto`):
//! a request as `devin-cli` makes it, and its stream of frames read as [`Ev`]s. Only an upstream
//! speaks it: a client's request goes [`plan`] (JSON, no credential) → [`encode`] (the protobuf,
//! with the account's session token and `devin-cli`'s metadata) → [`frame`].
//!
//! Ports CLIProxyAPI v8.1.20's `internal/runtime/executor/helps/devin_wire.go` (MIT):
//! `BuildDevinGetChatMessageRequest` and `BuildDevinClientMetadataBytes` (field by field),
//! `WrapConnectEnvelope`, `ReadConnectFrame`, `ParseDevinFrame`, `parseDevinToolCallDelta`,
//! `parseDevinUsageField` and `ParseDevinTrailerError`; and `devin_executor.go`'s
//! `consumeDevinFramesToInteractions` (tool calls joined by id, thinking and its signature, the
//! stop reason). Every value that presents the request as `devin-cli` is
//! [`crate::subscription::disguise::devin`].
//!
//! Model names are Devin's own ids (`swe-2-high`, `claude-opus-4-6-thinking`), with or without
//! `devin/` in front: CLIProxyAPI's catalogue of friendlier names isn't ported.

use super::WireError;
use super::ir::*;
use crate::Usage;
use crate::subscription::disguise::devin as cli;
use base64::Engine;
use serde_json::{Value, json};

/// The largest frame read (CLIProxyAPI's `maxConnectFrameSize`).
const MAX_FRAME: usize = 16 << 20;
/// Most tool calls one answer may make (`maxDevinToolCalls`).
const MAX_TOOL_CALLS: usize = 128;

const FLAG_COMPRESSED: u8 = 0x01;
const FLAG_END: u8 = 0x02;

fn invalid(msg: impl Into<String>) -> WireError {
    WireError::Invalid(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Requests.

/// A turn's prompt sources (`DevinPrompt.Source`).
const USER: u64 = 1;
const ASSISTANT: u64 = 2;
const TOOL: u64 = 4;

fn texts(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            Block::Image(Source::Url(u)) => Some(format!("[image: {u}]")),
            Block::File { name, .. } => Some(format!("[file: {}]", name.as_deref().unwrap_or("attached"))),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn images(blocks: &[Block]) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|b| match b {
            Block::Image(Source::Base64 { media_type, data }) => Some(json!({ "data": data, "mime": media_type })),
            _ => None,
        })
        .collect()
}

/// A client's request (in the internal form) as what [`encode`] makes Devin's from: the model's
/// id, the system prompt, the turns as Devin's prompts, the tools, and sampling.
pub(crate) fn plan(req: &Request, model: &str) -> Value {
    let mut prompts = Vec::new();
    for m in &req.messages {
        match m.role {
            Role::User => {
                // Tool results are prompts of their own, before what the person said.
                for b in &m.content {
                    if let Block::ToolResult { id, content, .. } = b {
                        prompts.push(json!({ "source": TOOL, "content": texts(content), "tool_call_id": id, "images": images(content) }));
                    }
                }
                let rest: Vec<Block> = m.content.iter().filter(|b| !matches!(b, Block::ToolResult { .. })).cloned().collect();
                let (content, imgs) = (texts(&rest), images(&rest));
                if !content.is_empty() || !imgs.is_empty() {
                    prompts.push(json!({ "source": USER, "content": content, "images": imgs }));
                }
            }
            Role::Assistant => {
                let mut thinking = String::new();
                let mut signature = None;
                let mut calls = Vec::new();
                for b in &m.content {
                    match b {
                        Block::Thinking { text, sig: Sig::Devin(s) } => {
                            thinking.push_str(text);
                            signature = Some(s.clone());
                        }
                        Block::ToolUse(u) => calls.push(json!({ "id": u.id, "name": u.name, "arguments": u.input })),
                        _ => {}
                    }
                }
                let mut p = json!({ "source": ASSISTANT, "content": texts(&m.content), "tool_calls": calls });
                // Thinking goes back only with Devin's own signature for it.
                if let Some(s) = signature {
                    p["thinking"] = Value::String(thinking);
                    p["signature"] = Value::String(s);
                }
                prompts.push(p);
            }
        }
    }
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| json!({ "name": t.name, "description": t.description.clone().unwrap_or_default(), "parameters": t.parameters.to_string() }))
        .collect();
    let model = model.strip_prefix("devin/").unwrap_or(model);
    json!({
        "model": model,
        "system": req.system.join("\n\n"),
        "prompts": prompts,
        "tools": tools,
        "temperature": req.temperature,
        "max_tokens": req.max_tokens,
    })
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn put_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    tag(out, field, 0);
    varint(out, v);
}

fn put_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    tag(out, field, 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_str(out: &mut Vec<u8>, field: u32, s: &str) {
    put_bytes(out, field, s.as_bytes());
}

fn put_f64(out: &mut Vec<u8>, field: u32, v: f64) {
    tag(out, field, 1);
    out.extend_from_slice(&v.to_bits().to_le_bytes());
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// `devin-cli`'s `ClientMetadata` (field 1).
fn metadata(token: &str) -> Vec<u8> {
    let mut m = Vec::new();
    put_str(&mut m, 1, cli::CLIENT_NAME);
    put_str(&mut m, 2, cli::CLIENT_VERSION);
    put_str(&mut m, 3, token);
    put_str(&mut m, 4, cli::LOCALE);
    put_str(&mut m, 5, cli::OS);
    put_str(&mut m, 7, cli::CLIENT_VERSION);
    put_str(&mut m, 12, cli::CLIENT_NAME);
    put_str(&mut m, 31, &cli::fingerprint());
    m
}

/// [`plan`]'s request as Devin's `GetChatMessageRequest`, on the account's session `token`, in
/// the conversation `cascade` (its prompt cache key and thread).
pub(crate) fn encode(plan: &Value, token: &str, cascade: &str) -> Result<Vec<u8>, WireError> {
    let model = s(plan, "model");
    if model.is_empty() {
        return Err(invalid("the request names no Devin model"));
    }
    let mut out = Vec::new();
    put_bytes(&mut out, 1, &metadata(token));
    let system = s(plan, "system");
    if !system.is_empty() {
        put_str(&mut out, 2, system);
    }
    let prompts = plan.get("prompts").and_then(Value::as_array).cloned().unwrap_or_default();
    for p in &prompts {
        let mut b = Vec::new();
        put_str(&mut b, 1, &crate::subscription::oauth::random_uuid());
        put_varint(&mut b, 2, p.get("source").and_then(Value::as_u64).unwrap_or(USER));
        put_str(&mut b, 3, s(p, "content"));
        for c in p.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let mut t = Vec::new();
            for (f, k) in [(1, "id"), (2, "name"), (3, "arguments")] {
                if !s(c, k).is_empty() {
                    put_str(&mut t, f, s(c, k));
                }
            }
            put_bytes(&mut b, 6, &t);
        }
        if !s(p, "tool_call_id").is_empty() {
            put_str(&mut b, 7, s(p, "tool_call_id"));
        }
        for i in p.get("images").and_then(Value::as_array).into_iter().flatten() {
            let mut img = Vec::new();
            put_str(&mut img, 1, s(i, "data"));
            put_str(&mut img, 2, if s(i, "mime").is_empty() { "image/png" } else { s(i, "mime") });
            put_bytes(&mut b, 10, &img);
        }
        if !s(p, "thinking").is_empty() {
            put_str(&mut b, 11, s(p, "thinking"));
        }
        // `<type>:<base64>`, as [`Decoder`] made it.
        if let Some((kind, sig)) = s(p, "signature").split_once(':')
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(sig)
            && !bytes.is_empty()
        {
            put_bytes(&mut b, 12, &bytes);
            if !kind.is_empty() {
                put_str(&mut b, 18, kind);
            }
        }
        put_bytes(&mut out, 3, &b);
    }
    put_varint(&mut out, 7, cli::REQUEST_FIELD_7);
    let mut config = Vec::new();
    put_varint(&mut config, 1, cli::CONFIG_FIELD_1);
    put_varint(&mut config, 2, plan.get("max_tokens").and_then(Value::as_u64).filter(|n| *n > 0).unwrap_or(cli::DEFAULT_MAX_TOKENS));
    put_varint(&mut config, 3, cli::CONFIG_FIELD_3);
    put_f64(&mut config, 5, plan.get("temperature").and_then(Value::as_f64).unwrap_or(cli::DEFAULT_TEMPERATURE));
    put_varint(&mut config, 7, cli::CONFIG_FIELD_7);
    put_f64(&mut config, 8, f64::from(cli::CONFIG_FIELD_8));
    put_bytes(&mut out, 8, &config);
    for t in plan.get("tools").and_then(Value::as_array).into_iter().flatten() {
        let mut b = Vec::new();
        put_str(&mut b, 1, s(t, "name"));
        if !s(t, "description").is_empty() {
            put_str(&mut b, 2, s(t, "description"));
        }
        if !s(t, "parameters").is_empty() {
            put_str(&mut b, 3, s(t, "parameters"));
        }
        put_bytes(&mut out, 10, &b);
    }
    // The thread: its id, the turn's ordinal in it (the answers so far), and the user-turn mark.
    let source = |p: &Value| p.get("source").and_then(Value::as_u64);
    let turn = prompts.iter().filter(|p| source(p) == Some(ASSISTANT)).count() as u64;
    let mut thread = Vec::new();
    put_str(&mut thread, 1, cascade);
    if turn > 0 {
        put_varint(&mut thread, 2, turn);
    }
    put_varint(&mut thread, 3, cli::THREAD_FIELD_3);
    let n = prompts.len();
    if n > 0 && source(&prompts[n - 1]) == Some(USER) && (turn == 0 || n < 2 || source(&prompts[n - 2]) != Some(USER)) {
        put_varint(&mut thread, 4, cli::THREAD_FIELD_4_AT_USER_TURN);
    }
    put_bytes(&mut out, 15, &thread);
    put_str(&mut out, 16, cascade);
    put_varint(&mut out, 20, cli::REQUEST_FIELD_20);
    put_str(&mut out, 21, model);
    Ok(out)
}

/// One Connect frame: a flag byte, the length, the message.
pub(crate) fn frame(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + message.len());
    out.push(0);
    out.extend_from_slice(&(message.len() as u32).to_be_bytes());
    out.extend_from_slice(message);
    out
}

// ---------------------------------------------------------------------------------------------
// Protobuf reading.

fn read_varint(b: &[u8], pos: &mut usize) -> Result<u64, WireError> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*pos).ok_or_else(|| invalid("a cut varint in Devin's answer"))?;
        *pos += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(invalid("a varint over 64 bits in Devin's answer"))
}

/// A message's fields: (number, a varint's value, or a length-delimited field's bytes).
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn fields(b: &[u8]) -> Result<Vec<(u32, Field<'_>)>, WireError> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < b.len() {
        let key = read_varint(b, &mut pos)?;
        let num = (key >> 3) as u32;
        let f = match key & 7 {
            0 => Field::Varint(read_varint(b, &mut pos)?),
            1 | 5 => {
                pos += if key & 7 == 1 { 8 } else { 4 };
                if pos > b.len() {
                    return Err(invalid("a cut fixed field in Devin's answer"));
                }
                Field::Fixed
            }
            2 => {
                // A length is checked against the bytes there, never trusted.
                let len = read_varint(b, &mut pos)?;
                let end = usize::try_from(len).ok().and_then(|l| pos.checked_add(l)).filter(|e| *e <= b.len()).ok_or_else(|| invalid("a field longer than Devin's frame"))?;
                let v = &b[pos..end];
                pos = end;
                Field::Bytes(v)
            }
            w => return Err(invalid(format!("wire type {w} in Devin's answer"))),
        };
        out.push((num, f));
    }
    Ok(out)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// ---------------------------------------------------------------------------------------------
// Streams.

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}

/// Devin's frames (fed as bytes arrive), as [`Ev`]s. Text and thinking stream; tool calls, which
/// come as deltas joined by id, are given whole when the answer ends.
#[derive(Default)]
pub(crate) struct Decoder {
    buf: Vec<u8>,
    started: bool,
    stopped: bool,
    ended: bool,
    next: usize,
    /// The open block and whether it's thinking.
    live: Option<(usize, bool)>,
    calls: Vec<Call>,
    last_call: Option<usize>,
    signature: Vec<u8>,
    signature_kind: String,
    /// Whether the signature went out on a thinking block already.
    signed: bool,
    stop: u64,
    usage: Usage,
}

impl Decoder {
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

    /// Closes the open block; a thinking block takes the signature with it.
    fn close(&mut self, out: &mut Vec<Ev>) {
        if let Some((i, thinking)) = self.live.take() {
            if thinking && !self.signature.is_empty() && !self.signed {
                out.push(Ev::Sig { index: i, sig: self.sig() });
                self.signed = true;
            }
            out.push(Ev::Close { index: i });
        }
    }

    fn sig(&self) -> Sig {
        Sig::Devin(format!("{}:{}", self.signature_kind, base64::engine::general_purpose::STANDARD.encode(&self.signature)))
    }

    fn text(&mut self, thinking: bool, t: &str, out: &mut Vec<Ev>) -> Result<(), WireError> {
        let i = match self.live {
            Some((i, th)) if th == thinking => i,
            _ => {
                let i = self.open(if thinking { Kind::Thinking } else { Kind::Text }, out)?;
                self.live = Some((i, thinking));
                i
            }
        };
        out.push(Ev::Delta { index: i, text: t.to_string() });
        Ok(())
    }

    /// Bytes of the response body as they arrive.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Ev>, WireError> {
        let mut out = Vec::new();
        if self.stopped || self.ended {
            return Ok(out);
        }
        self.buf.extend_from_slice(chunk);
        while self.buf.len() >= 5 && !self.stopped && !self.ended {
            let flag = self.buf[0];
            let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
            if len > MAX_FRAME {
                return Err(WireError::TooLarge(format!("a Devin frame of {len} bytes")));
            }
            if self.buf.len() < 5 + len {
                break;
            }
            let payload: Vec<u8> = self.buf.drain(..5 + len).skip(5).collect();
            if flag & FLAG_COMPRESSED != 0 {
                return Err(invalid("Devin sent a compressed frame, which roll didn't ask for"));
            }
            if flag & FLAG_END != 0 {
                self.trailer(&payload, &mut out);
            } else {
                self.message(&payload, &mut out)?;
            }
        }
        Ok(out)
    }

    /// The end-of-stream frame: JSON, an error or nothing (`ParseDevinTrailerError`).
    fn trailer(&mut self, payload: &[u8], out: &mut Vec<Ev>) {
        let v: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
        let Some(err) = v.get("error") else {
            self.ended = true;
            return;
        };
        self.stopped = true;
        let code = err.get("code").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        let message = err.get("message").and_then(Value::as_str).unwrap_or("Devin failed").to_string();
        let m = message.to_ascii_lowercase();
        let quota = ["quota", "credit", "acu", "exhausted", "limit"].iter().any(|w| m.contains(w));
        let kind = match code.as_str() {
            "resource_exhausted" => "rate_limit_error",
            "permission_denied" if m.contains("high demand") => "rate_limit_error",
            "failed_precondition" if quota => "rate_limit_error",
            "permission_denied" => "permission_error",
            "unauthenticated" => "authentication_error",
            "invalid_argument" if !m.contains("internal error") => "invalid_request_error",
            "failed_precondition" => "invalid_request_error",
            "unavailable" => "overloaded_error",
            _ => "api_error",
        };
        out.push(Ev::Error { kind: kind.into(), message });
    }

    /// One response message (`ParseDevinFrame`).
    fn message(&mut self, payload: &[u8], out: &mut Vec<Ev>) -> Result<(), WireError> {
        if !self.started {
            self.started = true;
            out.push(Ev::Start { id: None });
        }
        for (num, f) in fields(payload)? {
            match (num, f) {
                (5, Field::Varint(v)) if v != 0 => self.stop = v,
                (3, Field::Bytes(b)) if !b.is_empty() => self.text(false, &text(b), out)?,
                (9, Field::Bytes(b)) if !b.is_empty() => self.text(true, &text(b), out)?,
                (10, Field::Bytes(b)) => {
                    if self.signature.len() + b.len() > MAX_BUFFER {
                        return Err(WireError::TooLarge("Devin's signature is too large".into()));
                    }
                    self.signature.extend_from_slice(b);
                }
                (21, Field::Bytes(b)) => self.signature_kind = text(b),
                (6, Field::Bytes(b)) => self.call(b)?,
                (7, Field::Bytes(b)) => {
                    self.usage_from(b)?;
                    out.push(Ev::Usage(self.usage));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// A tool call's delta (`parseDevinToolCallDelta`): joined to the call of its id, else to the
    /// last one.
    fn call(&mut self, b: &[u8]) -> Result<(), WireError> {
        let (mut id, mut name, mut args, mut invalid_args) = (String::new(), String::new(), String::new(), String::new());
        for (num, f) in fields(b)? {
            if let Field::Bytes(v) = f {
                match num {
                    1 => id = text(v),
                    2 => name = text(v),
                    3 => args = text(v),
                    4 => invalid_args = text(v),
                    _ => {}
                }
            }
        }
        let at = if !id.is_empty() { self.calls.iter().position(|c| c.id == id) } else { self.last_call };
        let at = match at {
            Some(i) => i,
            None => {
                if self.calls.len() >= MAX_TOOL_CALLS {
                    return Ok(());
                }
                self.calls.push(Call { id: id.clone(), ..Default::default() });
                self.calls.len() - 1
            }
        };
        self.last_call = Some(at);
        let c = &mut self.calls[at];
        if c.id.is_empty() {
            c.id = id;
        }
        if !name.is_empty() {
            c.name = name;
        }
        let chunk = if args.is_empty() { invalid_args } else { args };
        if c.args.len() + chunk.len() > MAX_BUFFER {
            return Err(WireError::TooLarge("a Devin tool call's arguments are too large".into()));
        }
        c.args.push_str(&chunk);
        Ok(())
    }

    /// The usage field (`parseDevinUsageField`): uncached input, output, cache writes and reads.
    fn usage_from(&mut self, b: &[u8]) -> Result<(), WireError> {
        for (num, f) in fields(b)? {
            if let Field::Varint(v) = f {
                match num {
                    2 => self.usage.input = v,
                    3 => self.usage.output = v,
                    4 => self.usage.cache_write = v,
                    5 => self.usage.cache_read = v,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// The end of the body: the tool calls, then why it stopped.
    pub fn finish(&mut self) -> Vec<Ev> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        self.stopped = true;
        if !self.buf.is_empty() || !self.ended {
            out.push(Ev::Error { kind: "api_error".into(), message: "Devin's stream ended before it finished".into() });
            return out;
        }
        if !self.started {
            out.push(Ev::Start { id: None });
        }
        self.close(&mut out);
        // A signature with no thinking block left to carry it: an empty one of its own.
        if !self.signature.is_empty() && !self.signed {
            let i = self.next;
            self.next += 1;
            out.push(Ev::Open { index: i, kind: Kind::Thinking });
            out.push(Ev::Sig { index: i, sig: self.sig() });
            out.push(Ev::Close { index: i });
            self.signed = true;
        }
        let calls = std::mem::take(&mut self.calls);
        let tools = !calls.is_empty();
        for c in calls.into_iter().filter(|c| !c.name.is_empty()) {
            let i = self.next;
            self.next += 1;
            let id = if c.id.is_empty() { new_id("toolu_") } else { c.id };
            out.push(Ev::Open { index: i, kind: Kind::Tool { id, name: c.name, namespace: None, custom: false } });
            out.push(Ev::Delta { index: i, text: if c.args.trim().is_empty() { "{}".into() } else { c.args } });
            out.push(Ev::Close { index: i });
        }
        // 2 and 4 end a turn, 10 asks for tools (`StopReason`).
        out.push(Ev::Stop(if tools || self.stop == 10 { Stop::ToolUse } else { Stop::EndTurn }));
        out
    }
}

/// A whole answer's events as a response; an error event is `Err((rate limited, why))`.
pub(crate) fn collect(evs: Vec<Ev>) -> Result<Response, (bool, String)> {
    let mut content: Vec<Block> = Vec::new();
    let mut at: std::collections::HashMap<usize, usize> = Default::default();
    let mut r = Response { id: None, content: Vec::new(), stop: Stop::EndTurn, usage: Usage::default() };
    for ev in evs {
        match ev {
            Ev::Start { id } => r.id = id,
            Ev::Open { index, kind } => {
                at.insert(index, content.len());
                content.push(match kind {
                    Kind::Text => Block::Text(String::new()),
                    Kind::Thinking => Block::Thinking { text: String::new(), sig: Sig::None },
                    Kind::Redacted(d) => Block::Thinking { text: String::new(), sig: Sig::Redacted(d) },
                    Kind::Tool { id, name, namespace, custom } => Block::ToolUse(ToolUse { id, name, namespace, custom, input: String::new() }),
                });
            }
            Ev::Delta { index, text } => match at.get(&index).and_then(|i| content.get_mut(*i)) {
                Some(Block::Text(t)) | Some(Block::Thinking { text: t, .. }) => t.push_str(&text),
                Some(Block::ToolUse(u)) => u.input.push_str(&text),
                _ => {}
            },
            Ev::Sig { index, sig } => {
                if let Some(Block::Thinking { sig: s, .. }) = at.get(&index).and_then(|i| content.get_mut(*i)) {
                    *s = sig;
                }
            }
            Ev::Close { .. } => {}
            Ev::Usage(u) => merge_usage(&mut r.usage, u),
            Ev::Stop(s) => r.stop = s,
            Ev::Error { kind, message } => return Err((kind == "rate_limit_error", message)),
        }
    }
    r.content = content;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(fields: &[(u32, &[u8])]) -> Vec<u8> {
        let mut m = Vec::new();
        for (f, b) in fields {
            put_bytes(&mut m, *f, b);
        }
        m
    }

    #[test]
    fn a_request_is_devin_clis_message() {
        let plan = json!({ "model": "swe-2-high", "system": "be brief", "prompts": [{ "source": 1, "content": "hi" }], "tools": [], "temperature": null, "max_tokens": 100 });
        let b = encode(&plan, "devin-session-token$t", "c-1").unwrap();
        let top = fields(&b).unwrap();
        let get = |n: u32| top.iter().filter(|(f, _)| *f == n).map(|(_, v)| v).collect::<Vec<_>>();
        let Field::Bytes(meta) = get(1)[0] else { panic!() };
        let meta = fields(meta).unwrap();
        let strs: Vec<(u32, String)> = meta.iter().filter_map(|(n, f)| if let Field::Bytes(b) = f { Some((*n, text(b))) } else { None }).collect();
        assert_eq!(strs[0], (1, "chisel".into()));
        assert_eq!(strs[2], (3, "devin-session-token$t".into()));
        assert_eq!(strs.last().unwrap().1.len(), 732, "the fingerprint");
        assert!(matches!(get(21)[0], Field::Bytes(m) if *m == b"swe-2-high"));
        assert!(matches!(get(16)[0], Field::Bytes(c) if *c == b"c-1"));
        let Field::Bytes(thread) = get(15)[0] else { panic!() };
        let thread = fields(thread).unwrap();
        assert!(thread.iter().any(|(n, f)| *n == 4 && matches!(f, Field::Varint(14))), "a user turn is marked");
    }

    #[test]
    fn frames_become_events_and_a_trailer_error_is_a_rate_limit() {
        let mut d = Decoder::default();
        let mut body = frame(&message(&[(9, b"plan"), (10, b"\x01\x02"), (21, b"claude")]));
        body.extend(frame(&message(&[(3, b"hel")])));
        let mut call = Vec::new();
        put_str(&mut call, 1, "c1");
        put_str(&mut call, 2, "read");
        put_str(&mut call, 3, "{\"p\":");
        body.extend(frame(&message(&[(6, &call)])));
        let mut more = Vec::new();
        put_str(&mut more, 1, "c1");
        put_str(&mut more, 3, "1}");
        body.extend(frame(&message(&[(3, b"lo"), (6, &more)])));
        let mut end = frame(b"{}");
        end[0] = FLAG_END;
        body.extend(end);
        // Fed a byte at a time: frames are cut anywhere.
        let mut evs = Vec::new();
        for b in &body {
            evs.extend(d.push(std::slice::from_ref(b)).unwrap());
        }
        evs.extend(d.finish());
        let r = collect(evs).unwrap();
        assert_eq!(r.content[0], Block::Thinking { text: "plan".into(), sig: Sig::Devin("claude:AQI=".into()) });
        assert_eq!(r.content[1], Block::Text("hello".into()));
        assert!(matches!(&r.content[2], Block::ToolUse(u) if u.id == "c1" && u.name == "read" && u.input == "{\"p\":1}"));
        assert_eq!(r.stop, Stop::ToolUse);

        let mut d = Decoder::default();
        let mut err = frame(br#"{"error":{"code":"resource_exhausted","message":"out of credits"}}"#);
        err[0] = FLAG_END;
        let mut evs = d.push(&err).unwrap();
        evs.extend(d.finish());
        assert_eq!(collect(evs).unwrap_err(), (true, "out of credits".into()));
    }
}
