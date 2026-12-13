//! roll as an OAuth client of an upstream MCP server (docs/mcp.md, "A person's own sign-in"), as
//! MCP's authorization spec lays it out: the upstream's protected resource metadata (RFC 9728)
//! names its authorization server, whose metadata (RFC 8414, or OpenID Connect discovery) names
//! its endpoints; the code flow runs with PKCE S256 and the `resource` parameter (RFC 8707).
//!
//! Every URL here is someone else's choice (the upstream's, then its authorization server's), so
//! every request goes through the gateway's client (public addresses only, no redirects), is
//! checked as an upstream's own URL is, has a timeout, and is read up to a fixed size. Nothing an
//! authorization server answers is echoed: a refusal is roll's words and, at most, its error code.

use super::{Gateway, Secret};
use roll_access::upstreams::Upstream;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_MAX: usize = 256 << 10;
const TOKEN_MAX: usize = 64 << 10;
/// How long an authorization server's metadata is believed on this node.
const SERVER_FOR: Duration = Duration::from_secs(600);
const SERVERS_MAX: usize = 256;
/// A token's length at most (a JWT with claims fits), and a scope string's.
const TOKEN_LEN_MAX: usize = 16 << 10;
pub(super) const SCOPES_MAX: usize = 1024;
/// A lifetime an authorization server may name: past it, it's this.
const LIFETIME_MAX: i64 = 10 * 365 * 86_400;

/// What an upstream's protected resource metadata says.
pub(super) struct Protected {
    /// The upstream as its tokens name it (RFC 8707's `resource`).
    pub resource: String,
    /// Its authorization servers' issuers, as listed.
    pub issuers: Vec<String>,
    /// The scopes to ask for: its 401's, else every one it lists.
    pub scopes: Option<String>,
}

/// An authorization server, from its metadata.
pub(super) struct Server {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    /// It takes a Client ID Metadata Document's URL as a client id.
    pub documents: bool,
    /// It names itself on the redirect back (RFC 9207's `iss`).
    pub names_itself: bool,
    auth_methods: Vec<String>,
    /// The grants it says it takes (`grant_types_supported`).
    pub grant_types: Vec<String>,
}

/// roll as a client of one authorization server.
pub(super) struct Client {
    pub id: String,
    pub secret: Option<Secret>,
}

/// What a token endpoint granted.
pub(super) struct Granted {
    pub access: Secret,
    pub refresh: Option<Secret>,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
}

pub(super) enum GrantError {
    /// The authorization server said no: its error code (`invalid_grant`), a word.
    Denied(String),
    /// It couldn't be asked, or didn't answer a token: roll's words.
    Unreachable(String),
}

/// Scopes as they're sent: space-separated words of RFC 6749's characters, within a length.
pub(super) fn scopes(s: &str) -> Option<String> {
    let ok = |w: &&str| !w.is_empty() && w.bytes().all(|b| b == 0x21 || (0x23..=0x5b).contains(&b) || (0x5d..=0x7e).contains(&b));
    let words: Vec<&str> = s.split(' ').filter(ok).take(64).collect();
    let joined = words.join(" ");
    (!joined.is_empty() && joined.len() <= SCOPES_MAX).then_some(joined)
}

/// PKCE's S256 challenge for a verifier.
pub(super) fn challenge(verifier: &str) -> String {
    use base64::Engine;
    use roll_crypto::sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(roll_crypto::sha2::Sha256::digest(verifier.as_bytes()))
}

/// A parameter of a `WWW-Authenticate` challenge (`resource_metadata="…"`).
fn challenge_param(header: &str, name: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        from = end;
        // The whole parameter name, then `=`.
        if start > 0 && !matches!(header.as_bytes()[start - 1], b' ' | b',' | b'\t') {
            continue;
        }
        let rest = header[end..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        return Some(match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default().to_string(),
            None => rest.split([',', ' ']).next().unwrap_or_default().to_string(),
        });
    }
    None
}

/// What an upstream's 403 asks for when it's RFC 6750's `insufficient_scope`: the scopes its
/// `Bearer` challenge names (MCP's scope step-up), as scope words. `None` for any other 403, and
/// for one that names no scope: there's nothing to connect again for.
pub(super) fn insufficient_scope(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers.get_all(reqwest::header::WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok()).find_map(|h| {
        let bearer = h.trim_start().get(..6).is_some_and(|s| s.eq_ignore_ascii_case("bearer"));
        (bearer && challenge_param(h, "error").as_deref() == Some("insufficient_scope")).then(|| challenge_param(h, "scope").as_deref().and_then(scopes)).flatten()
    })
}

/// Whether tokens for `resource` are tokens for the upstream at `url`: the same origin, and the
/// upstream at or under its path.
fn covers(resource: &str, url: &url::Url) -> bool {
    let Ok(r) = url::Url::parse(resource) else { return false };
    if r.origin() != url.origin() || r.query().is_some() || r.fragment().is_some() {
        return false;
    }
    let (base, path) = (r.path().trim_end_matches('/'), url.path());
    base.is_empty() || path == base || path.strip_prefix(base).is_some_and(|rest| rest.starts_with('/'))
}

/// An issuer as RFC 8414 writes one: an https URL with no query or fragment, and nothing a URL
/// parser would quietly drop.
fn issuer_shaped(issuer: &str) -> bool {
    !issuer.bytes().any(|b| b <= 0x20 || b >= 0x7f) && url::Url::parse(issuer).is_ok_and(|u| u.query().is_none() && u.fragment().is_none())
}

/// Where an issuer's metadata may be: RFC 8414's well-known path, then OpenID Connect's two.
fn metadata_urls(issuer: &url::Url) -> Vec<String> {
    let origin = issuer.origin().ascii_serialization();
    let path = issuer.path().trim_end_matches('/');
    let mut out = vec![format!("{origin}/.well-known/oauth-authorization-server{path}"), format!("{origin}/.well-known/openid-configuration{path}")];
    if !path.is_empty() {
        out.push(format!("{origin}{path}/.well-known/openid-configuration"));
    }
    out
}

impl Gateway {
    /// A URL an upstream or its authorization server named, as roll may call it.
    fn outside(&self, url: &str, what: &str) -> Result<(), String> {
        self.check_url(url).map_err(|_| format!("{what} isn't an https URL on a public address"))
    }

    /// One request to a URL someone else chose: its status, its headers, and its body up to `limit`.
    async fn send(&self, req: reqwest::RequestBuilder, limit: usize) -> Result<(u16, reqwest::header::HeaderMap, Vec<u8>), String> {
        let words = |e: &reqwest::Error| if e.is_timeout() { "it timed out" } else if e.is_connect() { "it couldn't be connected to (a private address is never one)" } else { "the connection failed" }.to_string();
        let mut resp = req.timeout(TIMEOUT).send().await.map_err(|e| words(&e))?;
        let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
        let mut buf = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(c)) if buf.len() + c.len() > limit => return Err(format!("it answered more than the {} KiB roll reads", limit >> 10)),
                Ok(Some(c)) => buf.extend_from_slice(&c),
                Ok(None) => return Ok((status, headers, buf)),
                Err(e) => return Err(words(&e)),
            }
        }
    }

    /// A JSON document at a URL someone else chose: `None` unless it answers 200 with an object.
    async fn document(&self, url: &str, what: &str) -> Result<Option<Value>, String> {
        self.outside(url, what)?;
        let (status, _, body) = self.send(self.client.get(url).header("accept", "application/json"), METADATA_MAX).await?;
        Ok((status == 200).then(|| serde_json::from_slice::<Value>(&body).ok()).flatten().filter(Value::is_object))
    }

    /// What the upstream says about its own authorization (RFC 9728): asked without a token, its
    /// 401 names the metadata; else the metadata is at its well-known paths.
    pub(super) async fn protected_resource(&self, up: &Upstream) -> Result<Protected, String> {
        let url = url::Url::parse(&up.url).map_err(|_| "its URL doesn't read".to_string())?;
        self.outside(&up.url, "its URL")?;
        let probe = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": super::LEGACY[0], "capabilities": {}, "clientInfo": { "name": "roll-gateway", "version": env!("CARGO_PKG_VERSION") } } });
        let asked = self.client.post(&up.url).header("content-type", "application/json").header("accept", "application/json, text/event-stream").body(probe.to_string());
        let challenge: Vec<String> = match self.send(asked, super::HANDSHAKE_MAX).await {
            Ok((401, headers, _)) => headers.get_all(reqwest::header::WWW_AUTHENTICATE).iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect(),
            _ => Vec::new(),
        };
        let param = |name: &str| challenge.iter().find_map(|h| challenge_param(h, name));
        let origin = url.origin().ascii_serialization();
        let path = url.path().trim_end_matches('/');
        let mut candidates: Vec<String> = Vec::new();
        // Its own word for where the metadata is counts only on its own origin (where RFC 9728 puts it).
        if let Some(named) = param("resource_metadata").filter(|m| url::Url::parse(m).is_ok_and(|m| m.origin() == url.origin())) {
            candidates.push(named);
        }
        for c in [format!("{origin}/.well-known/oauth-protected-resource{path}"), format!("{origin}/.well-known/oauth-protected-resource")] {
            if !candidates.contains(&c) {
                candidates.push(c);
            }
        }
        for c in candidates {
            let Some(meta) = self.document(&c, "its protected resource metadata").await? else { continue };
            let issuers: Vec<String> = meta["authorization_servers"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|i| issuer_shaped(i)).take(8).map(str::to_string).collect();
            let Some(resource) = meta["resource"].as_str().filter(|r| r.len() <= super::URL_MAX && covers(r, &url)) else { continue };
            if issuers.is_empty() {
                continue;
            }
            let listed = meta["scopes_supported"].as_array().map(|s| s.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "));
            let scopes = param("scope").as_deref().and_then(scopes).or_else(|| listed.as_deref().and_then(scopes));
            return Ok(Protected { resource: resource.to_string(), issuers, scopes });
        }
        Err("it serves no protected resource metadata (RFC 9728) that names it and an authorization server".into())
    }

    /// An authorization server by its issuer, from its metadata (believed for ten minutes on this
    /// node). It must name itself as it was named, take the code flow with PKCE S256, and have
    /// its endpoints on public https addresses.
    pub(super) async fn authorization_server(&self, issuer: &str) -> Result<Arc<Server>, String> {
        if let Some((at, s)) = self.servers.lock().unwrap_or_else(|e| e.into_inner()).get(issuer)
            && at.elapsed() < SERVER_FOR
        {
            return Ok(s.clone());
        }
        if !issuer_shaped(issuer) {
            return Err("its authorization server's issuer isn't an https URL".into());
        }
        self.outside(issuer, "its authorization server's issuer")?;
        let parsed = url::Url::parse(issuer).map_err(|_| "its authorization server's issuer doesn't read".to_string())?;
        let mut found = None;
        for c in metadata_urls(&parsed) {
            if let Some(meta) = self.document(&c, "its authorization server's metadata").await?
                && meta["issuer"].as_str().is_some_and(|i| i.trim_end_matches('/') == issuer.trim_end_matches('/'))
            {
                found = Some(meta);
                break;
            }
        }
        let Some(meta) = found else { return Err("its authorization server serves no metadata (RFC 8414) that names it".into()) };
        let endpoint = |name: &str, required: bool| -> Result<Option<String>, String> {
            match meta[name].as_str().filter(|u| u.len() <= super::URL_MAX) {
                Some(u) if self.outside(u, "an endpoint").is_ok() => Ok(Some(u.to_string())),
                Some(_) if required => Err(format!("its authorization server's {name} isn't an https URL on a public address")),
                None if required => Err(format!("its authorization server names no {name}")),
                _ => Ok(None),
            }
        };
        let list = |name: &str| -> Vec<String> { meta[name].as_array().into_iter().flatten().filter_map(Value::as_str).take(32).map(str::to_string).collect() };
        if !list("code_challenge_methods_supported").iter().any(|m| m == "S256") {
            return Err("its authorization server doesn't say it takes PKCE with S256, which MCP requires".into());
        }
        if meta["response_types_supported"].is_array() && !list("response_types_supported").iter().any(|t| t == "code") {
            return Err("its authorization server doesn't take the authorization code flow".into());
        }
        let server = Arc::new(Server {
            issuer: issuer.to_string(),
            authorization_endpoint: endpoint("authorization_endpoint", true)?.unwrap_or_default(),
            token_endpoint: endpoint("token_endpoint", true)?.unwrap_or_default(),
            registration_endpoint: endpoint("registration_endpoint", false)?,
            revocation_endpoint: endpoint("revocation_endpoint", false)?,
            documents: meta["client_id_metadata_document_supported"] == true,
            names_itself: meta["authorization_response_iss_parameter_supported"] == true,
            auth_methods: list("token_endpoint_auth_methods_supported"),
            grant_types: list("grant_types_supported"),
        });
        let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        if servers.len() >= SERVERS_MAX {
            servers.clear();
        }
        servers.insert(issuer.to_string(), (Instant::now(), server.clone()));
        Ok(server)
    }

    /// Register roll as a public client with one redirect (RFC 7591): the client id, and a
    /// secret if the server issues one all the same.
    pub(super) async fn register_client(&self, server: &Server, redirect: &str) -> Result<Client, String> {
        let Some(endpoint) = &server.registration_endpoint else { return Err("its authorization server takes no dynamic client registration".into()) };
        self.outside(endpoint, "its registration endpoint")?;
        let body = json!({ "client_name": "roll", "redirect_uris": [redirect], "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none" });
        let req = self.client.post(endpoint).header("content-type", "application/json").header("accept", "application/json").body(body.to_string());
        let (status, _, answer) = self.send(req, TOKEN_MAX).await?;
        let answer: Value = serde_json::from_slice(&answer).unwrap_or(Value::Null);
        let printable = |s: &&str, max: usize| !s.is_empty() && s.len() <= max && s.bytes().all(|b| (0x20..0x7f).contains(&b));
        match answer["client_id"].as_str().filter(|c| printable(c, 512)) {
            Some(id) if matches!(status, 200 | 201) => Ok(Client { id: id.to_string(), secret: answer["client_secret"].as_str().filter(|s| printable(s, 4096)).map(|s| Secret(s.to_string())) }),
            _ => Err(format!("its authorization server didn't register roll as a client (HTTP {status})")),
        }
    }

    /// Where a person's browser goes to authorize roll.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn authorize_url(&self, server: &Server, client_id: &str, redirect: &str, state: &str, verifier: &str, resource: &str, scopes: Option<&str>) -> Result<String, String> {
        let mut url = url::Url::parse(&server.authorization_endpoint).map_err(|_| "its authorization endpoint doesn't read".to_string())?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code").append_pair("client_id", client_id).append_pair("redirect_uri", redirect).append_pair("state", state);
            q.append_pair("code_challenge", &challenge(verifier)).append_pair("code_challenge_method", "S256").append_pair("resource", resource);
            if let Some(s) = scopes {
                q.append_pair("scope", s);
            }
        }
        Ok(url.into())
    }

    /// One request to a token endpoint: `form` and roll's client authentication (its secret as
    /// HTTP Basic, or in the body where the server takes only that; a public client's id alone).
    async fn token_request(&self, endpoint: &str, server: &Server, client: &Client, form: &[(&str, &str)]) -> Result<(u16, Value), String> {
        use base64::Engine;
        self.outside(endpoint, "its token endpoint")?;
        let mut req = self.client.post(endpoint).header("content-type", "application/x-www-form-urlencoded").header("accept", "application/json");
        let in_body = !server.auth_methods.is_empty() && !server.auth_methods.iter().any(|m| m == "client_secret_basic") && server.auth_methods.iter().any(|m| m == "client_secret_post");
        // Written before anything is awaited: the serializer isn't `Send`.
        let body = {
            let mut body = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in form {
                body.append_pair(k, v);
            }
            match &client.secret {
                Some(secret) if !in_body => {
                    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
                    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", enc(&client.id), enc(&secret.0)));
                    let mut value = reqwest::header::HeaderValue::from_str(&format!("Basic {basic}")).map_err(|_| "roll's client credentials aren't a header value".to_string())?;
                    value.set_sensitive(true);
                    req = req.header(reqwest::header::AUTHORIZATION, value);
                }
                Some(secret) => {
                    body.append_pair("client_id", &client.id).append_pair("client_secret", &secret.0);
                }
                None => {
                    body.append_pair("client_id", &client.id);
                }
            }
            body.finish()
        };
        let (status, _, answer) = self.send(req.body(body), TOKEN_MAX).await?;
        Ok((status, serde_json::from_slice(&answer).unwrap_or(Value::Null)))
    }

    /// A grant at the token endpoint (a code, or a refresh token): the tokens, or why not.
    pub(super) async fn grant(&self, server: &Server, client: &Client, form: &[(&str, &str)]) -> Result<Granted, GrantError> {
        let (status, answer) = self.token_request(&server.token_endpoint, server, client, form).await.map_err(GrantError::Unreachable)?;
        if status != 200 {
            // Its error code is a word of RFC 6749's; anything else it says stays there.
            let code: String = answer["error"].as_str().unwrap_or_default().chars().filter(|c| c.is_ascii_lowercase() || *c == '_').take(64).collect();
            return Err(match (status, code.is_empty()) {
                (400 | 401 | 403, false) => GrantError::Denied(code),
                (401, true) => GrantError::Denied("invalid_client".into()),
                _ => GrantError::Unreachable(format!("its token endpoint answered HTTP {status}")),
            });
        }
        // What goes in a header later: one line of visible characters, within a length.
        let token = |name: &str| answer[name].as_str().filter(|t| !t.is_empty() && t.len() <= TOKEN_LEN_MAX && t.bytes().all(|b| (0x21..0x7f).contains(&b))).map(|t| Secret(t.to_string()));
        let Some(access) = token("access_token") else { return Err(GrantError::Unreachable("its token endpoint answered no usable access token".into())) };
        if !answer["token_type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("bearer")) {
            return Err(GrantError::Unreachable("its token endpoint answered a token that isn't a Bearer token".into()));
        }
        let expires_in = answer["expires_in"].as_i64().or_else(|| answer["expires_in"].as_f64().map(|f| f as i64)).or_else(|| answer["expires_in"].as_str().and_then(|s| s.parse().ok())).map(|s| s.clamp(0, LIFETIME_MAX));
        Ok(Granted { access, refresh: token("refresh_token"), expires_in, scope: answer["scope"].as_str().and_then(scopes) })
    }

    /// Tell the authorization server a token is done with (RFC 7009), where it takes that. Tried
    /// once; what it answers changes nothing here.
    pub(super) async fn revoke(&self, server: &Server, client: &Client, token: &Secret, hint: &str) {
        if let Some(endpoint) = &server.revocation_endpoint {
            let _ = self.token_request(endpoint, server, client, &[("token", token.0.as_str()), ("token_type_hint", hint)]).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an upstream and its authorization server say is read narrowly: a challenge's
    /// parameters by name, tokens only for a resource that is the upstream, metadata at the
    /// paths the RFCs give, scopes as words.
    #[test]
    fn metadata_is_read_narrowly() {
        let header = r#"Bearer realm="x", error="invalid_token", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp", scope="issues:read issues:write""#;
        assert_eq!(challenge_param(header, "resource_metadata").as_deref(), Some("https://mcp.example.com/.well-known/oauth-protected-resource/mcp"));
        assert_eq!(challenge_param(header, "scope").as_deref(), Some("issues:read issues:write"));
        assert_eq!(challenge_param(r#"Bearer xscope="a", scope=b"#, "scope").as_deref(), Some("b"), "a longer name isn't it");
        assert_eq!(challenge_param("Bearer", "scope"), None);
        let asked = |h: &str| {
            let mut m = reqwest::header::HeaderMap::new();
            m.insert(reqwest::header::WWW_AUTHENTICATE, h.parse().unwrap());
            insufficient_scope(&m)
        };
        assert_eq!(asked(r#"Bearer error="insufficient_scope", scope="issues write", error_description="more""#).as_deref(), Some("issues write"));
        assert_eq!(asked(r#"Bearer error="invalid_token", scope="write""#), None, "only insufficient_scope steps up");
        assert_eq!(asked(r#"Bearer error="insufficient_scope""#), None, "nothing named to ask for");

        let at = |u: &str| url::Url::parse(u).unwrap();
        assert!(covers("https://mcp.example.com/mcp", &at("https://mcp.example.com/mcp")));
        assert!(covers("https://mcp.example.com", &at("https://mcp.example.com/v1/mcp")) && covers("https://mcp.example.com/v1/", &at("https://mcp.example.com/v1/mcp")));
        assert!(!covers("https://mcp.example.com/mc", &at("https://mcp.example.com/mcp")), "a path is whole segments");
        assert!(!covers("https://other.example.com/mcp", &at("https://mcp.example.com/mcp")) && !covers("https://mcp.example.com:8443/mcp", &at("https://mcp.example.com/mcp")));
        assert!(!covers("https://mcp.example.com/mcp?x=1", &at("https://mcp.example.com/mcp")));

        assert!(issuer_shaped("https://auth.example.com/tenant") && !issuer_shaped("https://auth.example.com/?t=1") && !issuer_shaped("https://auth.example\n.com"));
        assert_eq!(
            metadata_urls(&at("https://auth.example.com/tenant/")),
            ["https://auth.example.com/.well-known/oauth-authorization-server/tenant", "https://auth.example.com/.well-known/openid-configuration/tenant", "https://auth.example.com/tenant/.well-known/openid-configuration"]
        );
        assert_eq!(metadata_urls(&at("https://auth.example.com")).len(), 2);

        assert_eq!(scopes("read  write \"quoted\" ok").as_deref(), Some("read write ok"));
        assert_eq!(scopes(""), None);
        // RFC 7636's own example.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    /// An authorization server's token endpoint is its choice, so a grant (an ID-JAG traded, or
    /// any other) goes only through the guarded client: a private address written out is refused
    /// before anything is sent, and a name that resolves to one isn't connected to.
    #[tokio::test]
    async fn a_private_token_endpoint_is_never_asked() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("access.db")), "access").unwrap();
        let access = roll_access::Access::with_db(db, roll_access::Config::default(), roll_access::Resolvers::default()).unwrap();
        let settings = super::super::Settings { allow_private: false, seal: None, secrets: None, locked: true, live_for: Duration::ZERO, api_url: "https://roll.test".into(), web_url: "https://roll.test".into(), origins: Vec::new(), stdio: None };
        let g = Gateway::new(access, settings).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = Client { id: "roll".into(), secret: Some(Secret("never-sent".into())) };
        for endpoint in [format!("http://127.0.0.1:{port}/token"), format!("https://127.0.0.1:{port}/token"), format!("https://[::1]:{port}/token"), format!("https://localhost:{port}/token")] {
            let server = Server { issuer: "https://auth.example.com".into(), authorization_endpoint: "https://auth.example.com/authorize".into(), token_endpoint: endpoint.clone(), registration_endpoint: None, revocation_endpoint: None, documents: false, names_itself: false, auth_methods: Vec::new(), grant_types: vec![super::super::ema::JWT_BEARER.into()] };
            match g.grant(&server, &client, &[("grant_type", super::super::ema::JWT_BEARER), ("assertion", "an-id-jag")]).await {
                Err(GrantError::Unreachable(why)) => assert!(why.contains("public address") || why.contains("private address"), "{endpoint}: {why}"),
                _ => panic!("{endpoint} was asked"),
            }
        }
        assert!(listener.accept().is_err(), "nothing reached the private address");
    }
}
