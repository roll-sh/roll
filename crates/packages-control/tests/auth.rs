//! The token flow: an anonymous pull of a public package, a private one's 401 and then a token,
//! a scope narrowed to what's allowed, a credential revoked between two requests of one token,
//! and a capability Location with no `Authorization`.

mod common;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

#[tokio::test]
async fn a_private_package_challenges_and_a_public_one_pulls_anonymously() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;

    // No credential: a challenge naming the realm, the service and the scope.
    let a = e.get("/v2/acme/api/manifests/1", None).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    let ch = a.header("www-authenticate").unwrap();
    assert_eq!(ch, r#"Bearer realm="http://registry.test/v2/token",service="registry.test",scope="repository:acme/api:pull""#);
    // The base answers a challenge too.
    assert_eq!(e.get("/v2/", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(e.get("/v2/", Some(&basic("rlc_acme"))).await.status, StatusCode::OK);
    // An anonymous token grants nothing on a private package, and says nothing about it.
    let anon = e.token(None, "repository:acme/api:pull").await;
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&anon)).await.status, StatusCode::UNAUTHORIZED);
    // A stranger's token: 404, the package's existence unsaid.
    let other = e.token(Some("rlc_other"), "repository:acme/api:pull").await;
    let a = e.get("/v2/acme/api/manifests/1", Some(&other)).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "a token without the scope asks again");
    let a = e.get("/v2/acme/api/manifests/1", Some(&basic("rlc_other"))).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::NOT_FOUND, "NAME_UNKNOWN"));

    // Public: anyone pulls, with or without a token.
    let a = e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), Some(json!({ "visibility": "public" }))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", String::from_utf8_lossy(&a.body));
    assert_eq!(e.get("/v2/acme/api/manifests/1", None).await.status, StatusCode::OK);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&anon)).await.status, StatusCode::OK);
    // Never pushes.
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", None, &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(a.header("www-authenticate").unwrap().contains("acme/api:push"));
}

#[tokio::test]
async fn a_token_gets_only_what_the_caller_may_do() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
    // rita reads acme: asking for pull and push gets pull.
    let rita = e.token(Some("rlc_rita"), "repository:acme/api:pull,push").await;
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&rita)).await.status, StatusCode::OK);
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&rita), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(a.header("www-authenticate").unwrap().contains(r#"error="insufficient_scope""#));
    // With her own credential directly (no token): a reader pushing is 403.
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&basic("rlc_rita")), &[], Body::empty()).await;
    assert_eq!((a.status, a.code().as_str()), (StatusCode::FORBIDDEN, "DENIED"));
    // `*` is pull and push, never delete.
    let star = e.token(Some("rlc_acme"), "repository:acme/api:*").await;
    let a = e.call(Method::DELETE, "/v2/acme/api/manifests/1", Some(&star), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "untagging is a push");
    let md = e.push_image(&tok, "acme/api", "2", "amd64", &[b"y"]).await;
    let a = e.call(Method::DELETE, &format!("/v2/acme/api/manifests/{md}"), Some(&star), &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    // A wrong password is a 401, never anonymous.
    let a = e.get("/v2/token?service=registry.test&scope=repository:acme/api:pull", Some(&basic("rlc_wrong"))).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    // Another service.
    let a = e.get("/v2/token?service=elsewhere&scope=repository:acme/api:pull", Some(&basic("rlc_acme"))).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    // containerd's OAuth2 form.
    let a = e.call(Method::POST, "/v2/token", None, &[("content-type", "application/x-www-form-urlencoded")], "grant_type=password&service=registry.test&scope=repository%3Aacme%2Fapi%3Apull&username=x&password=rlc_rita").await;
    assert_eq!(a.status, StatusCode::OK);
    let t = format!("Bearer {}", a.json()["access_token"].as_str().unwrap());
    assert_eq!(e.get("/v2/acme/api/manifests/2", Some(&t)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_token_stops_with_its_credential() {
    let e = env();
    let tok = e.push_token("rlc_acme", "acme/api").await;
    e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
    e.creds.add("rlc_temp", person("tess"));
    e.owners.allow("person:tess", &e.acme, packages_control::Perm::Read);
    let t = e.token(Some("rlc_temp"), "repository:acme/api:pull").await;
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&t)).await.status, StatusCode::OK);
    // Her permission goes: the same token reads nothing.
    e.owners.allow("person:tess", &e.acme, packages_control::Perm::None);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&t)).await.status, StatusCode::NOT_FOUND);
    e.owners.allow("person:tess", &e.acme, packages_control::Perm::Read);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&t)).await.status, StatusCode::OK);
    // The credential is revoked: the token is a 401.
    e.creds.revoke("rlc_temp");
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&t)).await.status, StatusCode::UNAUTHORIZED);
    // And it expires.
    let t = e.token(Some("rlc_rita"), "repository:acme/api:pull").await;
    e.at(T0 + 301_000);
    assert_eq!(e.get("/v2/acme/api/manifests/1", Some(&t)).await.status, StatusCode::UNAUTHORIZED);
    // A registry token is never accepted by the token endpoint as a password.
    let a = e.get("/v2/token?service=registry.test&scope=repository:acme/api:pull", Some(&t)).await;
    assert!(a.json()["token"].as_str().unwrap().starts_with("rlpk_anonymous"));
}

#[tokio::test]
async fn data_host_locations_carry_a_capability() {
    let e = env_with(|c| c.data_url = Some("http://data.registry.test".into()));
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let a = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], Body::empty()).await;
    let loc = a.header("location").unwrap();
    assert!(loc.starts_with("http://data.registry.test/v2/acme/api/blobs/uploads/upl_") && loc.contains("?_t=rlpk_"), "{loc}");
    let path = loc.trim_start_matches("http://data.registry.test");
    // No Authorization: the capability is enough.
    let a = e.call(Method::PATCH, path, None, &[], b"data".to_vec()).await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", String::from_utf8_lossy(&a.body));
    let d = digest(b"data");
    let a = e.call(Method::PUT, &format!("{path}&digest={d}"), None, &[], Body::empty()).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&a.body));
    // A wrong capability on an open upload is a 401.
    let open = e.call(Method::POST, "/v2/acme/api/blobs/uploads/", Some(&tok), &[], Body::empty()).await.header("location").unwrap();
    let bad = open.trim_start_matches("http://data.registry.test").replace("_t=rlpk_", "_t=rlpk_x");
    assert_eq!(e.call(Method::GET, &bad, None, &[], Body::empty()).await.status, StatusCode::UNAUTHORIZED);
    // A blob read redirects to the data host with a capability for that blob.
    let a = e.get(&format!("/v2/acme/api/blobs/{d}"), Some(&tok)).await;
    assert_eq!(a.status, StatusCode::TEMPORARY_REDIRECT);
    let to = a.header("location").unwrap();
    let path = to.trim_start_matches("http://data.registry.test");
    let a = e.get(path, None).await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.body.as_ref(), b"data");
    // It's for that blob only, and expires.
    let other = path.replace(&d, &digest(b"else"));
    assert_eq!(e.get(&other, None).await.status, StatusCode::UNAUTHORIZED);
    e.at(T0 + 601_000);
    assert_eq!(e.get(path, None).await.status, StatusCode::UNAUTHORIZED);
}

/// What an address may ask for before anybody knows who it is: ten wrong logins and `anon_rate` anonymous requests a minute, and
/// more for blobs. Whoever is signed in isn't counted.
#[tokio::test]
async fn an_address_is_counted_before_its_caller_is_known() {
    let e = env_with(|c| c.anon_rate = 3);
    let tok = e.push_token("rlc_acme", "acme/api").await;
    let d = e.push_image(&tok, "acme/api", "1", "amd64", &[b"x"]).await;
    let a = e.api(Method::PATCH, "/v1/packages/owners/acme/packages/api", Some("rlc_acme"), Some(json!({ "visibility": "public" }))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", String::from_utf8_lossy(&a.body));
    let ask = async |ip: &str, uri: &str, auth: Option<&str>| {
        let mut b = axum::http::Request::get(uri).extension(roll_auth::ClientIp(ip.parse().unwrap()));
        if let Some(a) = auth {
            b = b.header("authorization", a);
        }
        tower::ServiceExt::oneshot(e.router.clone(), b.body(axum::body::Body::empty()).unwrap()).await.unwrap().status().as_u16()
    };
    let (manifest, blob) = (format!("/v2/acme/api/manifests/{d}"), format!("/v2/acme/api/blobs/{}", digest(b"x")));
    let referrers = format!("/v2/acme/api/referrers/{d}");
    for uri in [manifest.as_str(), "/v2/acme/api/tags/list", &referrers] {
        assert_eq!(ask("2001:db8::1", uri, None).await, 200, "{uri}");
    }
    // (The whole /64 is one.)
    for uri in [manifest.as_str(), "/v2/acme/api/tags/list", &referrers] {
        assert_eq!(ask("2001:db8::2", uri, None).await, 429, "{uri}");
    }
    assert_eq!((ask("2001:db8::2", &blob, None).await, ask("2001:db8::2", &manifest, Some(&tok)).await, ask("192.0.2.1", &manifest, None).await), (200, 200, 200));
    let token = "/v2/token?scope=repository:acme/api:pull";
    for _ in 0..10 {
        assert_eq!(ask("192.0.2.1", token, Some(&basic("wrong"))).await, 401);
    }
    assert_eq!(ask("192.0.2.1", token, Some(&basic("rlc_acme"))).await, 429);
    assert_eq!((ask("192.0.2.2", token, Some(&basic("rlc_acme"))).await, ask("192.0.2.2", token, None).await), (200, 200));
}
