//! Subscription upstreams against mock providers (docs/code/gateway.md, "Subscriptions"): every
//! provider URL goes to one mock (`set_provider_base_for_tests`), so no test reaches a real
//! provider. One test per flow: each sign-in style (with its renewal), routing across accounts
//! on a 429, a refused renewal, and each protocol pair the providers add.

mod common;

use agent_proto::{AccountState, GatewaySigninStatus, SigninFlow, SigninState, SubscriptionProvider as P, UpstreamKind, UpstreamSpec};
use axum::response::Response;
use base64::Engine;
use common::*;
use model_gateway::{Gateway, Secret};
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

fn sub(p: P) -> UpstreamSpec {
    UpstreamSpec {
        id: p.upstream_id(),
        name: format!("{} subscription", p.label()),
        kind: UpstreamKind::Subscription,
        base_url: None,
        region: None,
        project: None,
        models: p.default_models().iter().map(|m| m.to_string()).collect(),
        responses: false,
        headers: vec![],
        allow_private: false,
        key_ref: None,
        disabled: false,
        provider: Some(p),
        cloak: None,
        priority: None,
        weight: None,
        disable_cooling: None,
    }
}

/// A gateway serving `p`'s subscription, every provider URL on `mock`.
async fn gateway(p: P, mock: &Mock) -> Gw {
    let gw = Gw::start(vec![sub(p)], vec![], &[]).await;
    gw.gw.set_provider_base_for_tests(Some(mock.url("")));
    gw
}

fn path(s: &Seen) -> &str {
    s.uri.split('?').next().unwrap_or_default()
}

fn form(s: &Seen) -> HashMap<String, String> {
    url::form_urlencoded::parse(&s.body).into_owned().collect()
}

fn jwt(claims: Value) -> String {
    let b = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
    format!("{}.{}.sig", b(br#"{"alg":"none"}"#), b(claims.to_string().as_bytes()))
}

async fn finished(gw: &Gateway, id: &str) -> GatewaySigninStatus {
    for _ in 0..150 {
        let s = gw.signin_status(id).expect("the sign-in is there");
        if s.state != SigninState::Waiting {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the sign-in never finished");
}

fn bearer(s: &Seen) -> String {
    s.header("authorization").unwrap_or_default().trim_start_matches("Bearer ").to_string()
}

/// Claude's browser sign-in: PKCE, the pasted `code#state`, the exchange, the account's request
/// with its token and the OAuth beta, then the sweep renewing it. Tokens never show.
#[tokio::test]
async fn claude_signs_in_by_browser_and_is_renewed() {
    let mock = Mock::start(|s| match path(s) {
        "/v1/oauth/token" => {
            let b = s.json();
            match b["grant_type"].as_str() {
                Some("authorization_code") if b["code"] == "the-code" => json(
                    200,
                    json!({ "access_token": "at-1", "refresh_token": "rt-1", "expires_in": 3600, "account": { "uuid": "u-1", "email_address": "ada@example.com" }, "organization": { "name": "Acme" } }),
                ),
                Some("refresh_token") if b["refresh_token"] == "rt-1" => json(200, json!({ "access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600 })),
                _ => json(400, json!({ "error": "invalid_grant" })),
            }
        }
        "/v1/messages" => json(200, messages_answer("claude-sonnet-4-5", 10, 3)),
        _ => status(404),
    })
    .await;
    let g = gateway(P::Claude, &mock).await;
    let started = g.gw.signin_start(P::Claude, None, None).await.unwrap();
    assert_eq!(started.flow, SigninFlow::Browser);
    let url = url::Url::parse(&started.url).unwrap();
    let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(q["code_challenge_method"], "S256");
    let done = g.gw.signin_finish(&started.id, &Secret::new(format!("the-code#{}", q["state"]))).await.unwrap();
    assert_eq!(done.state, SigninState::Done, "{done:?}");
    let exchange = mock.seen().into_iter().find(|s| path(s) == "/v1/oauth/token").unwrap().json();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(exchange["code_verifier"].as_str().unwrap().as_bytes()));
    assert_eq!(challenge, q["code_challenge"], "the verifier is the challenge's");
    let accounts = g.gw.accounts();
    assert_eq!((accounts.len(), accounts[0].label.as_deref(), accounts[0].email.as_deref()), (1, Some("Acme"), Some("ada@example.com")));

    let r = g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await;
    assert_eq!(r.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap();
    assert_eq!(bearer(&sent), "at-1");
    assert!(sent.header("anthropic-beta").unwrap().contains("oauth-2025-04-20"));
    assert!(sent.header("user-agent").is_some_and(|ua| ua.starts_with("claude-cli/")), "cloaked like Claude Code");
    assert!(sent.header("x-api-key").is_none());

    // The sweep renews a token close to expiring; the next request uses the new one.
    g.gw.sweep_accounts_for_tests(Duration::from_secs(7200)).await;
    let r = g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await;
    assert_eq!(r.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap()), "at-2");

    let shown = serde_json::to_string(&g.gw.status().await).unwrap();
    for secret in ["at-1", "at-2", "rt-1", "rt-2"] {
        assert!(!shown.contains(secret), "status shows {secret}");
    }
    // Signing the same account in again is the same account.
    let again = g.gw.signin_start(P::Claude, None, None).await.unwrap();
    let state = url::Url::parse(&again.url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    assert_eq!(g.gw.signin_finish(&again.id, &Secret::new(format!("the-code#{state}"))).await.unwrap().state, SigninState::Done);
    assert_eq!(g.gw.accounts().len(), 1);
}

/// Codex's device sign-in (pending until approved, then its code exchanged), and a Messages
/// client's request: translated to Responses, streamed by the backend, collected whole.
#[tokio::test]
async fn codex_signs_in_by_device_and_a_messages_client_gets_its_collected_answer() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p2 = polls.clone();
    let id_token = jwt(json!({ "email": "ada@example.com", "https://api.openai.com/auth": { "chatgpt_account_id": "acct-1", "chatgpt_plan_type": "plus" } }));
    let mock = Mock::start(move |s| match path(s) {
        "/api/accounts/deviceauth/usercode" => json(200, json!({ "user_code": "ABCD-EFGH", "device_auth_id": "dev-1", "interval": 1 })),
        "/api/accounts/deviceauth/token" if p2.fetch_add(1, Ordering::SeqCst) == 0 => json(403, json!({ "error": "pending" })),
        "/api/accounts/deviceauth/token" => json(200, json!({ "authorization_code": "ac-1", "code_verifier": "cv-1" })),
        "/oauth/token" => {
            let f = form(s);
            assert_eq!((f["code"].as_str(), f["code_verifier"].as_str()), ("ac-1", "cv-1"));
            json(200, json!({ "access_token": "cx-1", "refresh_token": "cr-1", "id_token": id_token, "expires_in": 3600 }))
        }
        "/backend-api/codex/responses" => {
            let completed = json!({ "type": "response.completed", "response": {
                "id": "resp_1", "object": "response", "status": "completed", "model": "gpt-5.5",
                "output": [{ "type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": [{ "type": "output_text", "text": "hello", "annotations": [] }] }],
                "usage": { "input_tokens": 5, "output_tokens": 2, "total_tokens": 7 }
            }});
            sse(&[
                format!("event: response.created\ndata: {}\n\n", json!({ "type": "response.created", "response": { "id": "resp_1", "status": "in_progress" } })),
                format!("event: response.output_text.delta\ndata: {}\n\n", json!({ "type": "response.output_text.delta", "delta": "hello" })),
                format!("event: response.completed\ndata: {completed}\n\n"),
            ])
        }
        _ => status(404),
    })
    .await;
    let g = gateway(P::Codex, &mock).await;
    let started = g.gw.signin_start(P::Codex, None, None).await.unwrap();
    assert_eq!((started.flow, started.code.as_deref()), (SigninFlow::Device, Some("ABCD-EFGH")));
    let done = finished(&g.gw, &started.id).await;
    assert_eq!(done.state, SigninState::Done, "{done:?}");
    assert_eq!(g.gw.accounts()[0].label.as_deref(), Some("ChatGPT plus"));

    let r = g.post("/v1/messages", &messages("gpt-5.5", false)).await;
    assert_eq!(r.status(), 200);
    let answer: Value = r.json().await.unwrap();
    assert_eq!(answer["content"][0]["text"], "hello", "{answer}");
    let sent = mock.seen().into_iter().find(|s| path(s) == "/backend-api/codex/responses").unwrap();
    assert_eq!((bearer(&sent).as_str(), sent.header("chatgpt-account-id")), ("cx-1", Some("acct-1")));
    let body = sent.json();
    assert_eq!((body["stream"].clone(), body["store"].clone()), (json!(true), json!(false)));
    assert_eq!(sent.header("originator"), Some("codex-tui"), "cloaked like Codex");
    assert!(sent.header("user-agent").is_some_and(|ua| ua.starts_with("codex-tui/")));
    let log = g.logged(1).await;
    assert_eq!((log[0].input_tokens, log[0].output_tokens), (5, 2), "usage counted like a key's");
}

/// GitHub's device flow (its errors answered with a 200), the user, Copilot's token exchange and
/// API host; a Chat request passed through; the exchange run again to renew.
#[tokio::test]
async fn copilot_signs_in_through_github_and_exchanges_for_its_token() {
    let polls = Arc::new(AtomicUsize::new(0));
    let exchanges = Arc::new(AtomicUsize::new(0));
    let (p2, e2) = (polls.clone(), exchanges.clone());
    let api = Arc::new(std::sync::Mutex::new(String::new()));
    let a2 = api.clone();
    let mock = Mock::start(move |s| match path(s) {
        "/login/device/code" => json(200, json!({ "device_code": "dc-1", "user_code": "WXYZ-1234", "verification_uri": "https://github.com/login/device", "interval": 1, "expires_in": 900 })),
        "/login/oauth/access_token" if p2.fetch_add(1, Ordering::SeqCst) == 0 => json(200, json!({ "error": "authorization_pending" })),
        "/login/oauth/access_token" => json(200, json!({ "access_token": "gho-1", "token_type": "bearer" })),
        "/user" => json(200, json!({ "login": "ada", "id": 42 })),
        "/copilot_internal/v2/token" => {
            let n = e2.fetch_add(1, Ordering::SeqCst) + 1;
            json(200, json!({ "token": format!("cop-{n}"), "expires_at": 4_000_000_000u64, "endpoints": { "api": a2.lock().unwrap().clone() } }))
        }
        "/chat/completions" => json(
            200,
            json!({ "id": "c1", "object": "chat.completion", "model": "gpt-4.1", "choices": [{ "index": 0, "message": { "role": "assistant", "content": "hi" }, "finish_reason": "stop" }], "usage": { "prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4 } }),
        ),
        _ => status(404),
    })
    .await;
    *api.lock().unwrap() = mock.url("");
    let g = gateway(P::Copilot, &mock).await;
    let started = g.gw.signin_start(P::Copilot, None, None).await.unwrap();
    assert_eq!(started.code.as_deref(), Some("WXYZ-1234"));
    assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);
    assert_eq!(g.gw.accounts()[0].label.as_deref(), Some("ada"));
    let gh = mock.seen().into_iter().find(|s| path(s) == "/copilot_internal/v2/token").unwrap();
    assert_eq!(bearer(&gh), "gho-1");

    let chat = json!({ "model": "gpt-4.1", "messages": [{ "role": "user", "content": "hi" }] });
    let r = g.post("/v1/chat/completions", &chat).await;
    assert_eq!(r.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/chat/completions").unwrap();
    assert_eq!(bearer(&sent), "cop-1");
    assert!(sent.header("x-github-api-version").is_some());
    assert!(sent.header("copilot-integration-id").is_none() && sent.header("editor-version").is_none(), "never presented as an editor");

    // Renewal is the exchange again.
    g.gw.sweep_accounts_for_tests(Duration::from_secs(4_000_000_000)).await;
    assert_eq!(exchanges.load(Ordering::SeqCst), 2);
    assert_eq!(g.post("/v1/chat/completions", &chat).await.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/chat/completions").unwrap()), "cop-2");
}

/// Kimi's device flow with its `X-Msh-*` headers (roll's own platform name, a device id roll
/// made), a Messages request passed through, and a refresh by form.
#[tokio::test]
async fn kimi_signs_in_by_device_with_its_own_headers_and_is_renewed() {
    let base = Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let mock = Mock::start(move |s| match path(s) {
        "/api/oauth/device_authorization" => {
            json(200, json!({ "device_code": "kd-1", "user_code": "KIMI-1", "verification_uri_complete": format!("{}/device?code=KIMI-1", b2.lock().unwrap()), "interval": 1 }))
        }
        "/api/oauth/token" => match form(s).get("grant_type").map(String::as_str) {
            Some("urn:ietf:params:oauth:grant-type:device_code") => json(200, json!({ "access_token": "km-1", "refresh_token": "kr-1", "expires_in": 3600 })),
            Some("refresh_token") => json(200, json!({ "access_token": "km-2", "refresh_token": "kr-2", "expires_in": 3600 })),
            _ => json(400, json!({ "error": "invalid_request" })),
        },
        "/coding/v1/messages" => json(200, messages_answer("kimi-k2", 4, 2)),
        _ => status(404),
    })
    .await;
    *base.lock().unwrap() = mock.url("");
    let g = gateway(P::Kimi, &mock).await;
    let started = g.gw.signin_start(P::Kimi, None, None).await.unwrap();
    assert!(started.url.ends_with("/device?code=KIMI-1"));
    assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);

    assert_eq!(g.post("/v1/messages", &messages("kimi-k2", false)).await.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/coding/v1/messages").unwrap();
    assert_eq!(bearer(&sent), "km-1");
    assert_eq!(sent.header("x-msh-platform"), Some("roll-gateway"));
    let device = sent.header("x-msh-device-id").unwrap().to_string();
    assert_eq!(device.len(), 36);
    let poll = mock.seen().into_iter().find(|s| path(s) == "/api/oauth/token").unwrap();
    assert_eq!(poll.header("x-msh-device-id"), Some(device.as_str()), "one device id per account");

    g.gw.sweep_accounts_for_tests(Duration::from_secs(7200)).await;
    assert_eq!(g.post("/v1/messages", &messages("kimi-k2", false)).await.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/coding/v1/messages").unwrap()), "km-2");
}

/// xAI's endpoints come from its discovery document (on its own host only), then a device flow;
/// a Responses request passed through.
#[tokio::test]
async fn xai_discovers_its_endpoints_then_signs_in_by_device() {
    let base = Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let id_token = jwt(json!({ "sub": "x-1", "email": "ada@example.com" }));
    let mock = Mock::start(move |s| {
        let b = b2.lock().unwrap().clone();
        match path(s) {
            "/.well-known/openid-configuration" => json(200, json!({ "device_authorization_endpoint": format!("{b}/oauth2/device"), "token_endpoint": format!("{b}/oauth2/token") })),
            "/oauth2/device" => json(200, json!({ "device_code": "xd-1", "user_code": "GROK-1", "verification_uri": format!("{b}/device"), "interval": 1 })),
            "/oauth2/token" => json(200, json!({ "access_token": "xa-1", "refresh_token": "xr-1", "expires_in": 3600, "id_token": id_token })),
            "/v1/responses" => json(
                200,
                json!({ "id": "resp_1", "object": "response", "status": "completed", "model": "grok-4", "output": [{ "type": "message", "id": "m1", "role": "assistant", "status": "completed", "content": [{ "type": "output_text", "text": "hi", "annotations": [] }] }], "usage": { "input_tokens": 3, "output_tokens": 1, "total_tokens": 4 } }),
            ),
            _ => status(404),
        }
    })
    .await;
    *base.lock().unwrap() = mock.url("");
    let g = gateway(P::Xai, &mock).await;
    let started = g.gw.signin_start(P::Xai, None, None).await.unwrap();
    assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);
    assert_eq!(g.gw.accounts()[0].email.as_deref(), Some("ada@example.com"));
    let r = g.post("/v1/responses", &json!({ "model": "grok-4", "input": "hi" })).await;
    assert_eq!(r.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/v1/responses").unwrap()), "xa-1");
}

/// Meta's device flow ends in a key it mints, used against the base URL it named; a Chat client's
/// request is translated to Responses and its answer back.
#[tokio::test]
async fn meta_signs_in_by_device_and_mints_its_key() {
    let base = Arc::new(std::sync::Mutex::new(String::new()));
    let b2 = base.clone();
    let mock = Mock::start(move |s| {
        let b = b2.lock().unwrap().clone();
        match path(s) {
            "/oidc/device/authorization/" => json(200, json!({ "device_code": "md-1", "user_code": "META-1", "verification_uri": format!("{b}/device"), "interval": 1 })),
            "/oidc/device/token/" => json(200, json!({ "access_token": "dca-1" })),
            "/muse-code/key" => json(200, json!({ "api_key": "mk-1", "base_url": format!("{b}/v1"), "user_email": "ada@example.com", "user_full_name": "Ada" })),
            "/v1/responses" => json(
                200,
                json!({ "id": "resp_1", "object": "response", "status": "completed", "model": "muse-spark", "output": [{ "type": "message", "id": "m1", "role": "assistant", "status": "completed", "content": [{ "type": "output_text", "text": "hi there", "annotations": [] }] }], "usage": { "input_tokens": 3, "output_tokens": 2, "total_tokens": 5 } }),
            ),
            _ => status(404),
        }
    })
    .await;
    *base.lock().unwrap() = mock.url("");
    let g = gateway(P::Meta, &mock).await;
    let started = g.gw.signin_start(P::Meta, None, None).await.unwrap();
    assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);
    let mint = mock.seen().into_iter().find(|s| path(s) == "/muse-code/key").unwrap();
    assert_eq!(bearer(&mint), "dca-1");
    let r = g.post("/v1/chat/completions", &json!({ "model": "muse-spark", "messages": [{ "role": "user", "content": "hi" }] })).await;
    assert_eq!(r.status(), 200);
    let answer: Value = r.json().await.unwrap();
    assert_eq!(answer["choices"][0]["message"]["content"], "hi there", "{answer}");
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1/responses").unwrap();
    assert_eq!(bearer(&sent), "mk-1");
    assert!(sent.json().get("input").is_some(), "sent as Responses");
}

/// Gemini CLI's sign-in against one mock: Google's token endpoint (code `code-<n>` is account n,
/// a refresh gives `ga-<n>-r`), its user, and Code Assist making the free tier's project.
/// `answer` serves Code Assist's generate calls.
fn google(answer: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> impl Fn(&Seen) -> Response + Send + Sync {
    move |s| match path(s) {
        "/token" => {
            let f = form(s);
            assert_eq!(f.get("client_secret").map(String::len), Some(35), "an installed app's secret goes with every call");
            match f.get("grant_type").map(String::as_str) {
                Some("authorization_code") => {
                    assert!(f.contains_key("code_verifier"));
                    let n = f["code"].trim_start_matches("code-").to_string();
                    json(200, json!({ "access_token": format!("ga-{n}"), "refresh_token": format!("gr-{n}"), "expires_in": 3599 }))
                }
                Some("refresh_token") => json(200, json!({ "access_token": format!("{}-r", f["refresh_token"].replace("gr-", "ga-")), "expires_in": 3599 })),
                _ => json(400, json!({ "error": "invalid_grant" })),
            }
        }
        "/oauth2/v1/userinfo" => {
            let n = bearer(s).trim_start_matches("ga-").to_string();
            json(200, json!({ "id": format!("g-{n}"), "email": format!("ada{n}@example.com") }))
        }
        "/v1internal:loadCodeAssist" => json(200, json!({ "allowedTiers": [{ "id": "free-tier", "name": "Gemini Code Assist for individuals", "isDefault": true }] })),
        "/v1internal:onboardUser" => {
            assert!(s.json().get("cloudaicompanionProject").is_none(), "the free tier makes its own project");
            json(200, json!({ "done": true, "response": { "cloudaicompanionProject": { "id": "proj-free" } } }))
        }
        _ => answer(s),
    }
}

async fn sign_gemini(gw: &Gateway, code: &str) -> GatewaySigninStatus {
    let s = gw.signin_start(P::GeminiCli, None, None).await.unwrap();
    assert_eq!(s.flow, SigninFlow::Browser);
    let u = url::Url::parse(&s.url).unwrap();
    let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
    assert_eq!((q["access_type"].as_str(), q["code_challenge_method"].as_str()), ("offline", "S256"));
    // What the browser lands on: Gemini CLI's loopback address, pasted back.
    gw.signin_finish(&s.id, &Secret::new(format!("http://localhost:8085/oauth2callback?code={code}&state={}", q["state"]))).await.unwrap()
}

/// Gemini CLI: Google's browser sign-in, Code Assist's project, and requests in Gemini's own API
/// inside Code Assist's envelope. A Messages client gets Gemini's answer (its thought signature
/// kept, and handed back on the next turn); a Chat client's stream gets Gemini's function call;
/// the sweep renews the token.
#[tokio::test]
async fn gemini_cli_signs_in_with_google_and_speaks_gemini_through_code_assist() {
    let mock = Mock::start(google(|s| match path(s) {
        "/v1internal:generateContent" => json(
            200,
            json!({ "response": {
                "responseId": "r-1",
                "candidates": [{ "content": { "role": "model", "parts": [{ "text": "thinking it over", "thought": true }, { "text": "hello", "thoughtSignature": "sig-1" }] }, "finishReason": "STOP" }],
                "usageMetadata": { "promptTokenCount": 9, "cachedContentTokenCount": 2, "candidatesTokenCount": 3, "thoughtsTokenCount": 4 },
            }}),
        ),
        "/v1internal:streamGenerateContent" => {
            let chunk = |v: Value| format!("data: {}\n\n", json!({ "response": v }));
            sse(&[
                chunk(json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "Let me look." }] } }] })),
                chunk(json!({
                    "candidates": [{ "content": { "role": "model", "parts": [{ "functionCall": { "name": "read_file", "args": { "path": "a.rs" } }, "thoughtSignature": "sig-2" }] }, "finishReason": "STOP" }],
                    "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 6 },
                })),
            ])
        }
        _ => status(404),
    }))
    .await;
    let g = gateway(P::GeminiCli, &mock).await;
    let done = sign_gemini(&g.gw, "code-1").await;
    assert_eq!(done.state, SigninState::Done, "{done:?}");
    let a = &g.gw.accounts()[0];
    assert_eq!((a.email.as_deref(), a.label.as_deref()), (Some("ada1@example.com"), Some("Gemini Code Assist for individuals")));

    // A Messages client, no stream: `generateContent` in the envelope; Gemini's answer as Messages.
    let r = g.post("/v1/messages", &messages("gemini-3-pro-preview", false)).await;
    assert_eq!(r.status(), 200);
    let answer: Value = r.json().await.unwrap();
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:generateContent").unwrap();
    assert_eq!(bearer(&sent), "ga-1");
    assert!(sent.header("user-agent").unwrap().starts_with("roll-gateway/"), "honest about who it is");
    assert!(sent.header("x-goog-api-client").is_none(), "never presented as Gemini CLI's SDK");
    let body = sent.json();
    assert_eq!((body["model"].as_str(), body["project"].as_str()), (Some("gemini-3-pro-preview"), Some("proj-free")));
    assert_eq!(body["request"]["contents"][0], json!({ "role": "user", "parts": [{ "text": "hi" }] }), "{body}");
    assert!(body["request"].get("model").is_none());
    let content = answer["content"].as_array().unwrap();
    assert_eq!(content[0], json!({ "type": "thinking", "thinking": "thinking it over", "signature": "" }));
    assert_eq!(content[1]["signature"], "roll-gem:sig-1", "the text's signature, kept for the client to hand back");
    assert_eq!(content[2], json!({ "type": "text", "text": "hello" }));
    let log = g.logged(1).await;
    assert_eq!((log[0].input_tokens, log[0].output_tokens), (7, 7), "usage from usageMetadata");

    // The next turn hands it back: the signature goes on its part again.
    let next = json!({ "model": "gemini-3-pro-preview", "max_tokens": 100, "messages": [
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": content.clone() },
        { "role": "user", "content": "and?" },
    ]});
    assert_eq!(g.post("/v1/messages", &next).await.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:generateContent").unwrap().json();
    assert_eq!(sent["request"]["contents"][1]["parts"], json!([{ "text": "hello", "thoughtSignature": "sig-1" }]), "{sent}");

    // A Chat client's stream with a tool: Gemini's function call reaches it as a tool call.
    let chat = json!({ "model": "gemini-3-pro-preview", "stream": true, "messages": [{ "role": "user", "content": "read a.rs" }],
        "tools": [{ "type": "function", "function": { "name": "read_file", "parameters": { "type": "object", "properties": { "path": { "type": "string" } }, "additionalProperties": false } } }] });
    let r = g.post("/v1/chat/completions", &chat).await;
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    assert!(text.contains("Let me look.") && text.contains("read_file") && text.contains(r#"\"path\":\"a.rs\""#), "{text}");
    assert!(text.contains(r#""finish_reason":"tool_calls""#) && text.trim_end().ends_with("[DONE]"), "{text}");
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:streamGenerateContent").unwrap();
    assert!(sent.uri.ends_with("?alt=sse"));
    let decl = &sent.json()["request"]["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["parametersJsonSchema"], json!({ "type": "object", "properties": { "path": { "type": "string" } } }), "a schema Gemini takes");

    // Renewal: Google's refresh grant (no new refresh token: the old one stays).
    g.gw.sweep_accounts_for_tests(Duration::from_secs(7200)).await;
    assert_eq!(g.post("/v1/messages", &messages("gemini-3-pro-preview", false)).await.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:generateContent").unwrap()), "ga-1-r");
    g.gw.sweep_accounts_for_tests(Duration::from_secs(7200)).await;
    assert_eq!(g.gw.accounts()[0].state, AccountState::Ready, "the kept refresh token renews again");

    // The same Google account signed in again is the same account.
    assert_eq!(sign_gemini(&g.gw, "code-1").await.state, SigninState::Done);
    assert_eq!(g.gw.accounts().len(), 1);
}

/// Two Google accounts: Code Assist's 429 names its wait in the body (`RetryInfo`), that account
/// cools for it and the request moves to the other; removing an account leaves the other serving.
#[tokio::test]
async fn a_gemini_429_cools_that_account_for_googles_wait_and_moves_on() {
    let mock = Mock::start(google(|s| match (path(s), bearer(s).as_str()) {
        ("/v1internal:generateContent", "ga-1") => json(
            429,
            json!({ "error": { "code": 429, "status": "RESOURCE_EXHAUSTED", "message": "quota", "details": [{ "@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "1800s" }] } }),
        ),
        ("/v1internal:generateContent", _) => json(200, json!({ "response": { "candidates": [{ "content": { "parts": [{ "text": "ok" }] }, "finishReason": "STOP" }] } })),
        _ => status(404),
    }))
    .await;
    let g = gateway(P::GeminiCli, &mock).await;
    assert_eq!(sign_gemini(&g.gw, "code-1").await.state, SigninState::Done);
    assert_eq!(sign_gemini(&g.gw, "code-2").await.state, SigninState::Done);
    assert_eq!(g.gw.accounts().len(), 2);

    for _ in 0..2 {
        let r = g.post("/v1/chat/completions", &json!({ "model": "gemini-2.5-pro", "messages": [{ "role": "user", "content": "hi" }] })).await;
        assert_eq!(r.status(), 200);
        let answer: Value = r.json().await.unwrap();
        assert_eq!(answer["choices"][0]["message"]["content"], "ok");
    }
    let first = g.gw.accounts().into_iter().find(|a| a.email.as_deref() == Some("ada1@example.com")).unwrap();
    assert_eq!(first.state, AccountState::Cooling);
    let wait = first.cooling_until.unwrap().saturating_sub(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64);
    assert!((1_700_000..=1_800_000).contains(&wait), "cools for Google's wait: {wait} ms");

    let second = g.gw.accounts().into_iter().find(|a| a.email.as_deref() == Some("ada2@example.com")).unwrap();
    assert!(g.gw.remove_account(&first.id).unwrap());
    assert_eq!(g.gw.accounts().iter().map(|a| a.id.clone()).collect::<Vec<_>>(), vec![second.id]);
    assert_eq!(g.post("/v1/chat/completions", &json!({ "model": "gemini-2.5-pro", "messages": [{ "role": "user", "content": "hi" }] })).await.status(), 200);
}

/// Two Claude accounts on one browser sign-in mock: `code-<n>` signs in account n.
fn claude_accounts(limited: Arc<AtomicBool>) -> impl Fn(&Seen) -> Response + Send + Sync {
    move |s| match path(s) {
        "/v1/oauth/token" => {
            let b = s.json();
            let code = b["code"].as_str().unwrap_or_default().to_string();
            json(200, json!({ "access_token": format!("at-{code}"), "refresh_token": format!("rt-{code}"), "expires_in": 3600, "account": { "uuid": code } }))
        }
        "/v1/messages" => {
            let t = bearer(s);
            if t == "at-1" || (t == "at-2" && limited.load(Ordering::SeqCst)) {
                Response::builder().status(429).header("retry-after", "120").header("content-type", "application/json").body(r#"{"type":"error","error":{"type":"rate_limit_error","message":"limit"}}"#.into()).unwrap()
            } else {
                json(200, messages_answer("claude-sonnet-4-5", 1, 1))
            }
        }
        _ => status(404),
    }
}

async fn sign_claude(gw: &Gateway, code: &str) {
    let s = gw.signin_start(P::Claude, Some(SigninFlow::Browser), None).await.unwrap();
    let state = url::Url::parse(&s.url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    assert_eq!(gw.signin_finish(&s.id, &Secret::new(format!("{code}#{state}"))).await.unwrap().state, SigninState::Done);
}

/// A 429 cools that account and the request goes to the next one (the owner pooled them); only
/// when every account cools does the client hear the 429, with its wait.
#[tokio::test]
async fn a_429_moves_the_request_to_the_next_account() {
    let limited = Arc::new(AtomicBool::new(false));
    let mock = Mock::start(claude_accounts(limited.clone())).await;
    let g = gateway(P::Claude, &mock).await;
    sign_claude(&g.gw, "1").await;
    sign_claude(&g.gw, "2").await;
    assert_eq!(g.gw.accounts().len(), 2);

    let r = g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await;
    assert_eq!(r.status(), 200);
    let log = g.logged(1).await;
    let attempts: Vec<(u16, bool)> = log[0].attempts.iter().map(|a| (a.status, a.account.is_some())).collect();
    assert_eq!(attempts, vec![(429, true), (200, true)], "{:?}", log[0].attempts);
    assert_ne!(log[0].attempts[0].account, log[0].attempts[1].account);
    let cooling: Vec<AccountState> = g.gw.accounts().iter().map(|a| a.state).collect();
    assert!(cooling.contains(&AccountState::Cooling) && cooling.contains(&AccountState::Ready), "{cooling:?}");

    // The cooling account isn't tried again while it cools.
    let before = mock.count();
    assert_eq!(g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await.status(), 200);
    assert_eq!(mock.count(), before + 1);

    limited.store(true, Ordering::SeqCst);
    let r = g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await;
    assert_eq!(r.status(), 429, "every account is rate limited");
    assert!(r.headers().get("retry-after").is_some());
    assert!(g.gw.accounts().iter().all(|a| a.state == AccountState::Cooling));
}

async fn offered(g: &Gw) -> Vec<String> {
    let v: Value = g.http.get(g.url("/v1/models")).bearer_auth(&g.key).send().await.unwrap().json().await.unwrap();
    v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect()
}

/// `GET /v1/models` answers what the subscription's provider lists for the account (a model out
/// today too), nothing before anyone signs in, and the known models when the provider won't say.
/// Codex's hidden models stay hidden, and OpenAI's plain-string `input` is made the list its
/// backend takes. A spent plan waits as long as Codex's error says.
#[tokio::test]
async fn a_subscription_lists_its_models_and_codex_takes_openais_requests() {
    let lists = Arc::new(AtomicBool::new(true));
    let spent = Arc::new(AtomicBool::new(false));
    let (l, sp) = (lists.clone(), spent.clone());
    let mock = Mock::start(move |s| match path(s) {
        "/api/accounts/deviceauth/usercode" => json(200, json!({ "user_code": "ABCD-EFGH", "device_auth_id": "dev-1", "interval": 1 })),
        "/api/accounts/deviceauth/token" => json(200, json!({ "authorization_code": "ac-1", "code_verifier": "cv-1" })),
        "/oauth/token" => json(200, json!({ "access_token": "cx-1", "refresh_token": "cr-1", "expires_in": 3600 })),
        "/backend-api/codex/models" if l.load(Ordering::SeqCst) => {
            assert!(s.uri.contains("client_version=") && bearer(s) == "cx-1");
            json(200, json!({ "models": [{ "slug": "gpt-99-new", "visibility": "list" }, { "slug": "gpt-reserve", "visibility": "hide" }] }))
        }
        "/backend-api/codex/responses" if sp.load(Ordering::SeqCst) => {
            json(429, json!({ "error": { "type": "usage_limit_reached", "message": "The usage limit has been reached", "resets_in_seconds": 10_800 } }))
        }
        "/backend-api/codex/responses" => {
            sse(&[format!("event: response.completed\ndata: {}\n\n", json!({ "type": "response.completed", "response": { "id": "resp_1", "object": "response", "status": "completed", "output": [] } }))])
        }
        _ => status(404),
    })
    .await;
    for listed in [true, false] {
        lists.store(listed, Ordering::SeqCst);
        let g = gateway(P::Codex, &mock).await;
        assert!(offered(&g).await.is_empty(), "nobody is signed in");
        let started = g.gw.signin_start(P::Codex, None, None).await.unwrap();
        assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);
        let models = offered(&g).await;
        if listed {
            assert_eq!(models, ["gpt-99-new"]);
            continue;
        }
        assert!(models.contains(&"gpt-6.3-astra".to_string()), "{models:?}");

        let r = g.post("/v1/responses", &json!({ "model": "gpt-99-new", "input": "hi", "user": "u", "max_tokens": 9 })).await;
        assert_eq!(r.status(), 200, "a model it doesn't list is still served");
        let sent = mock.seen().into_iter().rfind(|s| path(s) == "/backend-api/codex/responses").unwrap().json();
        assert_eq!(sent["input"], json!([{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }]));
        assert!(sent.get("user").is_none() && sent.get("max_tokens").is_none(), "{sent}");
        let items = json!([{ "role": "system", "content": "be brief" }, { "type": "function_call", "call_id": "c", "name": "f", "arguments": "" }]);
        assert_eq!(g.post("/v1/responses", &json!({ "model": "gpt-99-new", "input": items })).await.status(), 200);
        let sent = mock.seen().into_iter().rfind(|s| path(s) == "/backend-api/codex/responses").unwrap().json();
        assert_eq!((sent["input"][0]["role"].as_str(), sent["input"][1]["arguments"].as_str()), (Some("developer"), Some("{}")));

        spent.store(true, Ordering::SeqCst);
        for again in [false, true] {
            let before = mock.count();
            let r = g.post("/v1/responses", &json!({ "model": "gpt-99-new", "input": "hi" })).await;
            let wait: u64 = r.headers()["retry-after"].to_str().unwrap().parse().unwrap();
            assert!(r.status() == 429 && (10_700..=10_800).contains(&wait), "{wait}");
            assert_eq!(mock.count() - before, usize::from(!again), "not asked again before it resets");
        }
    }
}

/// Whose limit a Claude 429 is: one that names no limit rests nobody (one person's request never
/// stops everyone's), a model's own allowance rests that model only, and the plan's window rests
/// the account until it resets.
#[tokio::test]
async fn a_claude_429_rests_only_what_it_limits() {
    let mock = Mock::start(|s| {
        if path(s) != "/v1/messages" {
            return claude_accounts(Arc::default())(s);
        }
        let limited = |headers: &[(&str, &str)]| {
            let mut r = json(429, json!({ "type": "error", "error": { "type": "rate_limit_error", "message": "Error" } }));
            for (k, v) in headers {
                r.headers_mut().insert(axum::http::HeaderName::try_from(*k).unwrap(), v.parse().unwrap());
            }
            r
        };
        match s.json()["model"].as_str().unwrap() {
            "claude-refused" => limited(&[]),
            "claude-opus-5-5" => limited(&[("retry-after", "7200"), ("anthropic-ratelimit-unified-status", "rejected"), ("anthropic-ratelimit-unified-5h-status", "allowed")]),
            "claude-spent" => limited(&[("retry-after", "7200"), ("anthropic-ratelimit-unified-status", "rejected"), ("anthropic-ratelimit-unified-5h-status", "rejected")]),
            m => json(200, messages_answer(m, 1, 1)),
        }
    })
    .await;
    let g = gateway(P::Claude, &mock).await;
    sign_claude(&g.gw, "3").await;
    let ask = async |m: &str| g.post("/v1/messages", &messages(m, false)).await.status().as_u16();

    assert_eq!((ask("claude-refused").await, ask("claude-haiku-5-5").await), (429, 200));
    assert_eq!((ask("claude-opus-5-5").await, ask("claude-haiku-5-5").await), (429, 200));
    let before = mock.count();
    assert_eq!((ask("claude-opus-5-5").await, mock.count()), (429, before), "that model waits");
    assert_eq!(g.gw.accounts()[0].state, AccountState::Ready);

    assert_eq!((ask("claude-spent").await, ask("claude-haiku-5-5").await), (429, 429));
    assert_eq!(g.gw.accounts()[0].state, AccountState::Cooling);
    let status = g.gw.status().await;
    assert!(status.upstreams[0].cooling_until.is_some(), "{:?}", status.upstreams);
}

/// A paused account (its person's, "Your model access") takes no request and stays signed in;
/// resumed, it's in the turn again.
#[tokio::test]
async fn a_paused_account_takes_no_requests() {
    let mock = Mock::start(claude_accounts(Arc::new(AtomicBool::new(false)))).await;
    let g = gateway(P::Claude, &mock).await;
    sign_claude(&g.gw, "2").await;
    sign_claude(&g.gw, "3").await;
    let paused = g.gw.accounts()[0].id.clone();
    assert!(g.gw.pause_account(&paused, true).await.unwrap());
    for _ in 0..3 {
        assert_eq!(g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await.status(), 200);
    }
    let used: Vec<Option<String>> = g.logged(3).await.iter().flat_map(|l| l.attempts.iter().map(|a| a.account.clone())).collect();
    assert!(used.iter().all(|a| a.as_deref().is_some_and(|a| a != paused)), "{used:?}");
    let state = |gw: &Gateway| gw.accounts().into_iter().find(|a| a.id == paused).unwrap().state;
    assert_eq!(state(&g.gw), AccountState::Paused);
    assert!(g.gw.pause_account(&paused, false).await.unwrap());
    assert_eq!(state(&g.gw), AccountState::Ready);
    assert!(!g.gw.pause_account("gwa_nope", true).await.unwrap());
}

/// Claude subscriptions cloak non-native clients like Claude Code by default (CLIProxyAPI's
/// cloaking): the CLI headers, betas, billing and identity system blocks and a fake user id; a
/// native Claude Code request passes through with its own user agent and body. With an Anthropic
/// key next in the order, a plan 429 moves to the key (same provider, as CLIProxyAPI pools its
/// credentials).
#[tokio::test]
async fn claude_subscription_cloaks_non_native_clients_and_falls_back_to_a_key_on_429() {
    let limited = Arc::new(AtomicBool::new(false));
    let l2 = limited.clone();
    let plan_mock = Mock::start(move |s| match path(s) {
        "/v1/oauth/token" => json(200, json!({ "access_token": "at-1", "refresh_token": "rt-1", "expires_in": 3600, "account": { "uuid": "u-1" } })),
        "/v1/messages" if l2.load(Ordering::SeqCst) => {
            Response::builder().status(429).header("retry-after", "120").header("content-type", "application/json").body(r#"{"type":"error","error":{"type":"rate_limit_error","message":"plan limit"}}"#.into()).unwrap()
        }
        "/v1/messages" => json(200, messages_answer("claude-sonnet-4-5", 1, 1)),
        _ => status(404),
    })
    .await;
    let key_mock = Mock::start(|s| match path(s) {
        "/v1/messages" => {
            assert_eq!(s.header("x-api-key"), Some("sk-ant-test"));
            assert!(s.header("authorization").is_none());
            json(200, messages_answer("claude-sonnet-4-5", 2, 2))
        }
        _ => status(404),
    })
    .await;
    let plan = sub(P::Claude);
    let plan_id = plan.id.clone();
    let g = Gw::start(vec![plan, upstream("anthropic-key", UpstreamKind::Anthropic, &key_mock.url(""))], vec![], &[("anthropic-key", "sk-ant-test")]).await;
    g.gw.set_provider_base_for_tests(Some(plan_mock.url("")));
    sign_claude(&g.gw, "1").await;
    let plan_asks = || plan_mock.seen().iter().filter(|s| path(s) == "/v1/messages").count();
    let body_with_system = || {
        let mut b = messages("claude-sonnet-5-5", false);
        b["system"] = json!("be brief");
        b
    };

    // A non-native client is presented as Claude Code.
    let r = g.post("/v1/messages", &body_with_system()).await;
    assert_eq!(r.status(), 200);
    assert_eq!((plan_asks(), key_mock.count()), (1, 0));
    let sent = plan_mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap();
    assert_eq!((bearer(&sent).as_str(), sent.header("x-api-key")), ("at-1", None));
    assert_eq!(sent.header("user-agent"), Some("claude-cli/2.1.354 (external, cli)"));
    assert_eq!(sent.header("x-app"), Some("cli"));
    let betas = sent.header("anthropic-beta").unwrap();
    assert!(betas.contains("claude-code-20250219") && betas.contains("oauth-2025-04-20") && betas.contains("interleaved-thinking-2025-05-14"), "{betas}");
    let body = sent.json();
    let system = body["system"].as_array().unwrap();
    assert!(system[0]["text"].as_str().unwrap().starts_with("x-anthropic-billing-header: cc_version=2.1.354."), "{system:?}");
    assert_eq!(system[1]["text"], "You are Claude Code, Anthropic's official CLI for Claude.");
    assert!(!system.iter().any(|b| b["text"] == "be brief"), "caller system moved out of the top-level slot: {system:?}");
    let messages_arr = body["messages"].as_array().unwrap();
    assert!(messages_arr[1]["content"].as_array().unwrap().iter().any(|p| p["text"] == "be brief"), "{messages_arr:?}");
    let user_id: Value = serde_json::from_str(body["metadata"]["user_id"].as_str().unwrap()).unwrap();
    assert!(user_id["device_id"].as_str().is_some_and(|d| d.len() == 64), "{user_id}");

    // Native Claude Code keeps its own user agent and body shape.
    let native = g
        .http
        .post(g.url("/v1/messages"))
        .bearer_auth(&g.key)
        .header("user-agent", "claude-cli/2.2.0 (external, cli)")
        .header("x-app", "cli")
        .header("anthropic-beta", "claude-code-20250219")
        .json(&body_with_system())
        .send()
        .await
        .unwrap();
    assert_eq!(native.status(), 200);
    let sent = plan_mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap();
    assert_eq!(sent.header("user-agent"), Some("claude-cli/2.2.0 (external, cli)"));
    let body = sent.json();
    assert_eq!(body["system"], "be brief", "native passthrough");
    assert!(body.get("metadata").is_none(), "{body}");
    assert_eq!(plan_asks(), 2);

    // A plan 429 moves to the Anthropic key next in the order and reports both attempts.
    limited.store(true, Ordering::SeqCst);
    let r = g.post("/v1/messages", &body_with_system()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(key_mock.count(), 1);
    let log = g.logged(3).await;
    let attempts: Vec<(&str, u16)> = log[0].attempts.iter().map(|a| (a.upstream.as_str(), a.status)).collect();
    assert_eq!(attempts, vec![(plan_id.as_str(), 429), ("anthropic-key", 200)], "{:?}", log[0].attempts);

    // While the plan cools, requests go straight to the key.
    let before = plan_asks();
    assert_eq!(g.post("/v1/messages", &body_with_system()).await.status(), 200);
    assert_eq!((plan_asks(), key_mock.count()), (before, 2));
}

/// Per-upstream cloak settings (agent-proto `CloakSpec`) customize the client baseline, the
/// sdk-cli entrypoint, strict mode, the system prefix and text replacements, and `never` turns
/// cloaking off.
#[tokio::test]
async fn cloak_settings_change_the_identity_and_rewrites() {
    let mock = Mock::start(|s| match path(s) {
        "/v1/oauth/token" => json(200, json!({ "access_token": "at-1", "refresh_token": "rt-1", "expires_in": 3600, "account": { "uuid": "u-1" } })),
        "/v1/messages" => json(200, messages_answer("claude-sonnet-4-5", 1, 1)),
        _ => status(404),
    })
    .await;
    let mut plan = sub(P::Claude);
    plan.cloak = Some(agent_proto::CloakSpec {
        mode: agent_proto::CloakMode::Always,
        strict_mode: true,
        entrypoint: Some("sdk-cli".into()),
        system_prompt_prefix: Some("extra prefix".into()),
        user_agent: Some("claude-cli/9.9.9 (external, cli)".into()),
        sensitive_words_replace: vec![("secret".into(), "hidden".into())],
        ..Default::default()
    });
    let g = Gw::start(vec![plan.clone()], vec![], &[]).await;
    g.gw.set_provider_base_for_tests(Some(mock.url("")));
    sign_claude(&g.gw, "1").await;
    let mut b = messages("claude-sonnet-4-5", false);
    b["system"] = json!("caller secret prompt");
    b["messages"][0]["content"] = json!("say secret");
    assert_eq!(g.post("/v1/messages", &b).await.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap();
    assert_eq!(sent.header("user-agent"), Some("claude-cli/9.9.9 (external, sdk-cli)"));
    let betas = sent.header("anthropic-beta").unwrap();
    assert!(betas.contains("claude-code-20250219") && !betas.contains("redact-thinking-2026-02-12"), "{betas}");
    let body = sent.json();
    let system = body["system"].as_array().unwrap();
    assert_eq!(system[1]["text"], "You are a Claude agent, built on Anthropic's Claude Agent SDK.");
    assert_eq!(system[2]["text"], "extra prefix");
    assert!(!system.iter().any(|b| b["text"].as_str().is_some_and(|t| t.contains("caller"))), "strict mode drops the caller system");
    assert_eq!(body["tools"], json!([]), "sdk-cli has an empty tools list");
    let user = &body["messages"][0]["content"];
    assert!(user.as_array().unwrap().iter().any(|p| p["text"] == "say hidden"), "{user}");

    // `never` passes the caller's own shape through.
    plan.cloak = Some(agent_proto::CloakSpec { mode: agent_proto::CloakMode::Never, ..Default::default() });
    g.gw.apply(settings(g.port, vec![plan], vec![]), keys(&[])).await;
    let r = g.http.post(g.url("/v1/messages")).bearer_auth(&g.key).header("user-agent", "opencode/1.0").json(&b).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1/messages").unwrap();
    assert!(sent.header("user-agent").is_some_and(|ua| ua.starts_with("roll-gateway/")));
    let body = sent.json();
    assert_eq!(body["system"], "caller secret prompt");
    assert!(body.get("metadata").is_none());
}

/// Codex subscriptions cloak non-native clients as the Codex CLI by default; the cloak identity
/// is configurable, and a plan 429 moves to the OpenAI key next in the order.
#[tokio::test]
async fn codex_subscription_cloaks_non_native_clients_and_falls_back_to_a_key_on_429() {
    let limited = Arc::new(AtomicBool::new(false));
    let l2 = limited.clone();
    let plan_mock = Mock::start(move |s| match path(s) {
        "/api/accounts/deviceauth/usercode" => json(200, json!({ "user_code": "ABCD-EFGH", "device_auth_id": "dev-1", "interval": 1 })),
        "/api/accounts/deviceauth/token" => json(200, json!({ "authorization_code": "ac-1", "code_verifier": "cv-1" })),
        "/oauth/token" => json(200, json!({ "access_token": "cx-1", "refresh_token": "cr-1", "expires_in": 3600 })),
        "/backend-api/codex/responses" if l2.load(Ordering::SeqCst) => {
            json(429, json!({ "error": { "type": "usage_limit_reached", "message": "The usage limit has been reached", "resets_in_seconds": 600 } }))
        }
        "/backend-api/codex/responses" => {
            let completed = json!({ "type": "response.completed", "response": {
                "id": "resp_1", "object": "response", "status": "completed", "model": "gpt-5.5",
                "output": [{ "type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": [{ "type": "output_text", "text": "hello", "annotations": [] }] }],
                "usage": { "input_tokens": 5, "output_tokens": 2, "total_tokens": 7 }
            }});
            sse(&[format!("event: response.completed\ndata: {completed}\n\n")])
        }
        _ => status(404),
    })
    .await;
    let key_mock = Mock::start(|s| match path(s) {
        "/v1/responses" => {
            assert_eq!(s.header("authorization"), Some("Bearer sk-oai-test"));
            json(200, json!({ "id": "resp_k", "object": "response", "status": "completed", "model": "gpt-5.5", "output": [], "usage": { "input_tokens": 2, "output_tokens": 1, "total_tokens": 3 } }))
        }
        _ => status(404),
    })
    .await;
    let mut plan = sub(P::Codex);
    plan.cloak = Some(agent_proto::CloakSpec {
        mode: agent_proto::CloakMode::Auto,
        user_agent: Some("codex_cli_rs/9.9.9".into()),
        originator: Some("codex_cli_rs".into()),
        ..Default::default()
    });
    let plan_id = plan.id.clone();
    let g = Gw::start(vec![plan, upstream("openai-key", UpstreamKind::Openai, &key_mock.url("/v1"))], vec![], &[("openai-key", "sk-oai-test")]).await;
    g.gw.set_provider_base_for_tests(Some(plan_mock.url("")));
    let started = g.gw.signin_start(P::Codex, None, None).await.unwrap();
    assert_eq!(finished(&g.gw, &started.id).await.state, SigninState::Done);
    let plan_asks = || plan_mock.seen().iter().filter(|s| path(s) == "/backend-api/codex/responses").count();
    let ask = |ua: &str, originator: Option<&str>| {
        let r = g.http.post(g.url("/v1/responses")).bearer_auth(&g.key).json(&json!({ "model": "gpt-5.5", "input": "hi" }));
        let r = if ua.is_empty() { r } else { r.header("user-agent", ua) };
        match originator {
            Some(o) => r.header("originator", o),
            None => r,
        }
    };

    // A generic client is presented as the configured Codex identity.
    let r = ask("opencode/0.10.0", None).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!((plan_asks(), key_mock.count()), (1, 0));
    let sent = plan_mock.seen().into_iter().rfind(|s| path(s) == "/backend-api/codex/responses").unwrap();
    assert_eq!((bearer(&sent).as_str(), sent.header("x-api-key")), ("cx-1", None));
    assert_eq!(sent.header("user-agent"), Some("codex_cli_rs/9.9.9"));
    assert_eq!(sent.header("originator"), Some("codex_cli_rs"));

    // A plan 429 moves to the OpenAI key next in the order and reports both attempts.
    limited.store(true, Ordering::SeqCst);
    let r = ask("opencode/0.10.0", None).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(key_mock.count(), 1);
    let log = g.logged(2).await;
    let attempts: Vec<(&str, u16)> = log[0].attempts.iter().map(|a| (a.upstream.as_str(), a.status)).collect();
    assert_eq!(attempts, vec![(plan_id.as_str(), 429), ("openai-key", 200)], "{:?}", log[0].attempts);

    // While the plan cools, requests go straight to the key.
    let before = plan_asks();
    assert_eq!(ask("opencode/0.10.0", None).send().await.unwrap().status(), 200);
    assert_eq!((plan_asks(), key_mock.count()), (before, 2));
}

/// A renewal the provider refuses signs the account out (kept across a restart), and the
/// request isn't sent on a stale token.
#[tokio::test]
async fn a_refused_renewal_signs_the_account_out() {
    let mock = Mock::start(|s| match path(s) {
        "/v1/oauth/token" if s.json()["grant_type"] == "authorization_code" => {
            json(200, json!({ "access_token": "at-1", "refresh_token": "rt-1", "expires_in": 60, "account": { "uuid": "u-1" } }))
        }
        "/v1/oauth/token" => json(400, json!({ "error": "invalid_grant", "error_description": "refresh token revoked" })),
        "/v1/messages" => json(200, messages_answer("claude-sonnet-4-5", 1, 1)),
        _ => status(404),
    })
    .await;
    let g = gateway(P::Claude, &mock).await;
    sign_claude(&g.gw, "c").await;
    // Its token expires within the renewal lead: renewed first, refused.
    let r = g.post("/v1/messages", &messages("claude-sonnet-4-5", false)).await;
    assert_eq!(r.status(), 502);
    assert!(!mock.seen().iter().any(|s| path(s) == "/v1/messages"), "nothing sent on a token that couldn't be renewed");
    let a = &g.gw.accounts()[0];
    assert_eq!(a.state, AccountState::SignedOut);
    assert!(a.error.as_deref().unwrap().contains("sign in again"));

    let reopened = Gateway::open(g.dir.path()).await.unwrap();
    assert_eq!(reopened.accounts()[0].state, AccountState::SignedOut, "kept across a restart");
    assert!(g.gw.remove_account(&a.id).unwrap());
    assert!(g.gw.accounts().is_empty());
}

/// Antigravity's sign-in mock: Google's token endpoint on the IDE's client (`code-<n>` is account
/// n, a refresh gives `aa-<n>-r`), the user, and Code Assist making the project as the IDE asks.
/// `answer` serves the generate calls.
fn antigravity(answer: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> impl Fn(&Seen) -> Response + Send + Sync {
    move |s| match path(s) {
        "/token" => {
            let f = form(s);
            assert!(f["client_id"].starts_with("1071006060591-"), "the IDE's client");
            assert!(f.contains_key("client_secret"));
            match f.get("grant_type").map(String::as_str) {
                Some("authorization_code") => {
                    let n = f["code"].trim_start_matches("code-").to_string();
                    json(200, json!({ "access_token": format!("aa-{n}"), "refresh_token": format!("ar-{n}"), "expires_in": 3599 }))
                }
                Some("refresh_token") => json(200, json!({ "access_token": format!("{}-r", f["refresh_token"].replace("ar-", "aa-")), "expires_in": 3599 })),
                _ => json(400, json!({ "error": "invalid_grant" })),
            }
        }
        "/oauth2/v2/userinfo" => {
            let n = bearer(s).trim_start_matches("aa-").to_string();
            json(200, json!({ "id": format!("g-{n}"), "email": format!("ag{n}@example.com") }))
        }
        "/v1internal:loadCodeAssist" => {
            assert!(s.header("user-agent").unwrap().starts_with("antigravity/hub/"), "as the IDE");
            let b = s.json();
            assert_eq!((b["metadata"]["ideType"].as_str(), b["mode"].as_str()), (Some("ANTIGRAVITY"), Some("FULL_ELIGIBILITY_CHECK")));
            json(200, json!({ "allowedTiers": [{ "id": "free-tier", "isDefault": true }], "currentTier": { "id": "free-tier", "name": "Antigravity free" } }))
        }
        "/v1internal:onboardUser" => {
            assert_eq!(s.json()["tierId"], "free-tier");
            let n = bearer(s).trim_start_matches("aa-").to_string();
            json(200, json!({ "done": true, "response": { "cloudaicompanionProject": { "id": format!("proj-{n}") } } }))
        }
        _ => answer(s),
    }
}

async fn sign_antigravity(gw: &Gateway, code: &str) -> GatewaySigninStatus {
    let s = gw.signin_start(P::Antigravity, None, None).await.unwrap();
    assert_eq!(s.flow, SigninFlow::Browser);
    let q: HashMap<String, String> = url::Url::parse(&s.url).unwrap().query_pairs().into_owned().collect();
    assert!(q["client_id"].starts_with("1071006060591-") && q["scope"].contains("auth/aicode"), "the IDE's sign-in");
    gw.signin_finish(&s.id, &Secret::new(format!("http://localhost:51121/oauth-callback?code={code}&state={}", q["state"]))).await.unwrap()
}

/// Antigravity, as the IDE (at the owner's request): the IDE's Google sign-in and project, its
/// user agent and envelope on every request (Gemini's API inside), two accounts with a 429 moving
/// the request to the other, and renewal on the IDE's client.
#[tokio::test]
async fn antigravity_signs_in_as_the_ide_and_moves_past_a_429() {
    let mock = Mock::start(antigravity(|s| match (path(s), bearer(s).as_str()) {
        ("/v1internal:streamGenerateContent", "aa-1") => json(429, json!({ "error": { "code": 429, "status": "RESOURCE_EXHAUSTED", "message": "quota", "details": [{ "retryDelay": "60s" }] } })),
        ("/v1internal:streamGenerateContent", _) => {
            let chunk = |v: Value| format!("data: {}\n\n", json!({ "response": v }));
            sse(&[chunk(json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": "hello" }] }, "finishReason": "STOP" }], "usageMetadata": { "promptTokenCount": 4, "candidatesTokenCount": 1 } }))])
        }
        _ => status(404),
    }))
    .await;
    let g = gateway(P::Antigravity, &mock).await;
    assert_eq!(sign_antigravity(&g.gw, "code-1").await.state, SigninState::Done);
    assert_eq!(sign_antigravity(&g.gw, "code-2").await.state, SigninState::Done);
    let accounts = g.gw.accounts();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().all(|a| a.label.as_deref() == Some("Antigravity free")));

    for _ in 0..2 {
        let r = g.post("/v1/messages", &messages("claude-sonnet-4-6", true)).await;
        assert_eq!(r.status(), 200);
        let text = r.text().await.unwrap();
        assert!(text.contains("hello") && text.contains("message_stop"), "{text}");
    }
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:streamGenerateContent").unwrap();
    assert!(sent.header("user-agent").unwrap().starts_with("antigravity/hub/2.37.0 (aidev_client;"), "the IDE's user agent");
    let b = sent.json();
    assert_eq!((b["userAgent"].as_str(), b["requestType"].as_str(), b["model"].as_str()), (Some("antigravity"), Some("agent"), Some("claude-sonnet-4-6")));
    assert_eq!(b["project"], "proj-2");
    assert!(b["requestId"].as_str().unwrap().starts_with("agent/"));
    assert_eq!(b["request"]["sessionId"], b["request"]["labels"]["cascade_id"]);
    assert_eq!(b["request"]["contents"][0]["parts"][0]["text"], "hi");
    let first = g.gw.accounts().into_iter().find(|a| a.email.as_deref() == Some("ag1@example.com")).unwrap();
    assert_eq!(first.state, AccountState::Cooling);

    // Renewal on the IDE's client.
    g.gw.sweep_accounts_for_tests(Duration::from_secs(7200)).await;
    assert_eq!(g.post("/v1/messages", &messages("claude-sonnet-4-6", true)).await.status(), 200);
    assert_eq!(bearer(&mock.seen().into_iter().rfind(|s| path(s) == "/v1internal:streamGenerateContent").unwrap()), "aa-2-r");
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A protobuf message of length-delimited `fields` and varint `numbers`.
fn pb(fields: &[(u64, &[u8])], numbers: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (f, b) in fields {
        varint(&mut out, (f << 3) | 2);
        varint(&mut out, b.len() as u64);
        out.extend_from_slice(b);
    }
    for (f, v) in numbers {
        varint(&mut out, f << 3);
        varint(&mut out, *v);
    }
    out
}

fn connect(flag: u8, m: &[u8]) -> Vec<u8> {
    let mut out = vec![flag];
    out.extend_from_slice(&(m.len() as u32).to_be_bytes());
    out.extend_from_slice(m);
    out
}

/// Devin, as `devin-cli` (at the owner's request): the CLI's sign-in with its code pasted back,
/// the session token as its Connect-RPC auth with no user agent and a Sentry trace, the request
/// carrying `devin-cli`'s metadata, an out-of-credits trailer moving the request to the next
/// account, and an answer's frames read back as Messages and as a Chat stream.
#[tokio::test]
async fn devin_signs_in_as_devin_cli_and_a_rate_limit_moves_on() {
    let mock = Mock::start(|s| match path(s) {
        "/auth/cli/token" => {
            let b = s.json();
            assert!(b["code_verifier"].as_str().is_some_and(|v| !v.is_empty()));
            let n = b["code"].as_str().unwrap().trim_start_matches("code-").to_string();
            json(200, json!({ "token": format!("eyJ-{n}") }))
        }
        "/v3/self" => {
            let n = bearer(s).trim_start_matches("devin-session-token$eyJ-").to_string();
            json(200, json!({ "user_name": format!("dev{n}"), "user_id": format!("u-{n}"), "org_id": "o" }))
        }
        "/exa.api_server_pb.ApiServerService/GetChatMessage" => {
            let auth = s.header("authorization").unwrap_or_default().to_string();
            if auth.contains("eyJ-1") {
                let err = br#"{"error":{"code":"resource_exhausted","message":"out of credits"}}"#;
                return bytes(200, "application/connect+proto", connect(2, err));
            }
            let mut body = connect(0, &pb(&[(3, b"hel")], &[]));
            body.extend(connect(0, &pb(&[(3, b"lo")], &[(5, 2)])));
            body.extend(connect(0, &pb(&[(7, &pb(&[], &[(2, 6), (3, 2)]))], &[])));
            body.extend(connect(2, b"{}"));
            bytes(200, "application/connect+proto", body)
        }
        _ => status(404),
    })
    .await;
    let g = gateway(P::Devin, &mock).await;
    for n in ["1", "2"] {
        let s = g.gw.signin_start(P::Devin, None, None).await.unwrap();
        let q: HashMap<String, String> = url::Url::parse(&s.url).unwrap().query_pairs().into_owned().collect();
        assert_eq!((q["cli_pkce_marker"].as_str(), q["code_challenge_method"].as_str()), ("1", "S256"));
        // The page shows a code; it's pasted back as it is.
        let done = g.gw.signin_finish(&s.id, &Secret::new(format!("code-{n}"))).await.unwrap();
        assert_eq!(done.state, SigninState::Done, "{done:?}");
    }
    let accounts = g.gw.accounts();
    assert_eq!(accounts.iter().filter_map(|a| a.label.clone()).collect::<std::collections::BTreeSet<_>>(), ["dev1".to_string(), "dev2".to_string()].into());

    for _ in 0..2 {
        let r = g.post("/v1/messages", &messages("swe-2-high", false)).await;
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["content"][0]["text"], "hello", "{v}");
        assert_eq!((v["usage"]["input_tokens"].as_u64(), v["usage"]["output_tokens"].as_u64()), (Some(6), Some(2)));
    }
    let sent = mock.seen().into_iter().rfind(|s| path(s) == "/exa.api_server_pb.ApiServerService/GetChatMessage").unwrap();
    assert_eq!(sent.header("authorization"), Some("Basic devin-session-token$eyJ-2-devin-session-token$eyJ-2"));
    assert_eq!(sent.header("content-type"), Some("application/connect+proto"));
    assert!(sent.header("user-agent").is_none(), "devin-cli sends none");
    assert!(sent.header("sentry-trace").is_some_and(|t| t.len() == 32 + 1 + 16 + 2));
    let body = &sent.body[..];
    assert_eq!(body[0], 0);
    assert_eq!(u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize, body.len() - 5);
    let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    assert!(has(b"chisel") && has(b"3000.10.21") && has(b"swe-2-high") && has(b"devin-session-token$eyJ-2"), "devin-cli's metadata and the model");
    let one = g.gw.accounts().into_iter().find(|a| a.label.as_deref() == Some("dev1")).unwrap();
    assert_eq!(one.state, AccountState::Cooling, "out of credits cools that account");

    // A Chat client's stream.
    let chat = json!({ "model": "devin/swe-2-high", "stream": true, "messages": [{ "role": "user", "content": "hi" }] });
    let r = g.post("/v1/chat/completions", &chat).await;
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    assert!(text.contains("hel") && text.contains("lo") && text.contains(r#""finish_reason":"stop""#) && text.trim_end().ends_with("[DONE]"), "{text}");

    // No renewal: the session token doesn't expire.
    g.gw.sweep_accounts_for_tests(Duration::from_secs(4_000_000_000)).await;
    assert!(g.gw.accounts().iter().all(|a| a.state != AccountState::SignedOut));
}
