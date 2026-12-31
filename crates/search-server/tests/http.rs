//! The node over HTTP: framing, keep-alive and pipelining, compression, HEAD, limits, auth and
//! tenant routing, TLS with SNI, idle unload.

// Spawned tasks hold the node's request futures, which hold reqwest's HTTP/2 client state (h2,
// on in builds with crates that enable it); their `Send` proof nests past the default 128.
#![recursion_limit = "256"]

mod common;

use common::*;
use search_server::{Catalog, ClusterSpec, ListenOptions, MemoryStores, Node, NodeConfig};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// A catalog that can't be asked just now.
struct Unread;

#[async_trait::async_trait]
impl Catalog for Unread {
    async fn lookup(&self, _: &str) -> anyhow::Result<Option<ClusterSpec>> {
        anyhow::bail!("no answer")
    }
}

/// Whether there is such a cluster can't be told: nobody is let in, and nobody hears that their credentials are wrong.
#[tokio::test]
async fn a_login_that_cant_be_looked_up_is_to_be_tried_again() {
    let node = Node::new(Arc::new(Unread), Arc::new(MemoryStores::new()), NodeConfig::default());
    let (addr, _task) = search_server::spawn("127.0.0.1:0", node, ListenOptions::default()).await.unwrap();
    // `c1:pw1`.
    let r = send(addr, "GET", "/", &[("Authorization", "Basic YzE6cHcx")], b"").await;
    assert_eq!(r.status, 503, "{}", r.text());
}

/// The wire as Elasticsearch answers it: the root and its product header (no `Date`),
/// keep-alive and pipelining, HEAD's length without a body, method and content-type errors, a
/// repeated `X-Opaque-Id`, and request lines and headers past Netty's limits.
#[tokio::test]
async fn http_framing_like_elasticsearch() {
    let t = start_dev().await;
    let r = send(t.addr, "GET", "/", &[], b"").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("X-elastic-product"), Some("Elasticsearch"));
    assert!(r.text().contains("\"cluster_name\" : \"dev\""), "{}", r.text());
    assert!(r.text().contains("\"tagline\" : \"You Know, for Search\""));
    assert_eq!(r.header("date"), None);

    // Three requests written back to back on one connection.
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    let mut batch = request("PUT", "/pipelined", &[("Content-Type", "application/json")], b"{}");
    batch.extend(request("GET", "/pipelined/_settings?filter_path=*.settings.index.number_of_shards", &[], b""));
    batch.extend(request("HEAD", "/pipelined", &[], b""));
    s.write_all(&batch).await.unwrap();
    let mut buf = Vec::new();
    let a = read_response(&mut s, &mut buf, false).await;
    let b = read_response(&mut s, &mut buf, false).await;
    let c = read_response(&mut s, &mut buf, true).await;
    assert_eq!(a.status, 200, "{}", a.text());
    assert_eq!(b.text(), r#"{"pipelined":{"settings":{"index":{"number_of_shards":"1"}}}}"#);
    assert_eq!(c.status, 200);
    // The connection stays usable.
    let d = send_on(&mut s, "GET", "/_cluster/health?filter_path=status", &[], b"").await;
    assert_eq!(d.text(), r#"{"status":"yellow"}"#);

    let get = send(t.addr, "GET", "/missing-index", &[], b"").await;
    let head = send(t.addr, "HEAD", "/missing-index", &[], b"").await;
    assert_eq!((get.status, head.status), (404, 404));
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-length").map(|l| l.parse::<usize>().unwrap()), Some(get.body.len()));

    let r = send(t.addr, "DELETE", "/_cluster/health", &[], b"").await;
    assert_eq!((r.status, r.header("Allow")), (405, Some("GET")));
    let r = send(t.addr, "OPTIONS", "/_cluster/health", &[], b"").await;
    assert_eq!((r.status, r.header("Allow")), (200, Some("GET")));
    let r = send(t.addr, "PUT", "/idx", &[("Content-Type", "text/csv")], b"a,b").await;
    assert_eq!(r.status, 406);
    let r = send(t.addr, "GET", "/_cluster/health", &[("X-Opaque-Id", "a"), ("X-Opaque-Id", "b")], b"").await;
    assert_eq!(r.status, 400);
    assert_eq!(
        r.text(),
        r#"{"error":{"root_cause":[{"type":"illegal_argument_exception","reason":"multiple values for single-valued header [X-Opaque-Id]."}],"type":"illegal_argument_exception","reason":"multiple values for single-valued header [X-Opaque-Id]."},"status":400}"#
    );
    assert_eq!(r.header("X-Opaque-Id"), Some("a"));

    // `GET <path> HTTP/1.1` of exactly 4096 bytes passes; one more byte doesn't.
    let path = |len: usize| format!("/{}", "a".repeat(len - "GET  HTTP/1.1".len() - 1));
    let r = send(t.addr, "GET", &path(4096), &[], b"").await;
    assert_eq!(r.status, 404, "{}", r.text());
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    s.write_all(&request("GET", &path(4097), &[], b"")).await.unwrap();
    let raw = String::from_utf8_lossy(&until_closed(&mut s).await).into_owned();
    assert!(raw.starts_with("HTTP/1.1 400 "), "{raw}");
    assert!(
        raw.ends_with(r#"{"error":{"root_cause":[{"type":"too_long_http_line_exception","reason":"An HTTP line is larger than 4096 bytes."}],"type":"too_long_http_line_exception","reason":"An HTTP line is larger than 4096 bytes."},"status":400}"#),
        "{raw}"
    );
    // Header lines (without their CRLFs) may total 16384 bytes. `request` adds `Host: localhost`.
    let host = "Host: localhost".len();
    let value = |total: usize| "b".repeat(total - host - "X-Big: ".len());
    let ok = value(16384);
    let r = send(t.addr, "GET", "/", &[("X-Big", &ok)], b"").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let big = value(16385);
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    s.write_all(&request("GET", "/", &[("X-Big", &big)], b"")).await.unwrap();
    let raw = String::from_utf8_lossy(&until_closed(&mut s).await).into_owned();
    assert!(raw.starts_with("HTTP/1.1 400 "), "{raw}");
    assert!(
        raw.ends_with(r#"{"error":{"root_cause":[{"type":"too_long_http_header_exception","reason":"HTTP header is larger than 16384 bytes."}],"type":"too_long_http_header_exception","reason":"HTTP header is larger than 16384 bytes."},"status":400}"#),
        "{raw}"
    );
}

/// Compression as Elasticsearch does it: gzip, `x-gzip` and raw or zlib `deflate` bodies in,
/// gzip out unless `q=0`, never on a HEAD, large answers gzipped off the worker threads with
/// the same result; a body cut after its gzip header is an empty body, and one that isn't gzip
/// closes the connection unanswered.
#[tokio::test]
async fn compression_like_elasticsearch() {
    let t = start_dev().await;
    let gzip = |b: &[u8]| {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(b).unwrap();
        z.finish().unwrap()
    };
    let json = ("Content-Type", "application/json");
    let r = send(t.addr, "PUT", "/zipped", &[json, ("Content-Encoding", "gzip")], &gzip(br#"{"settings":{"number_of_replicas":0}}"#)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send(t.addr, "GET", "/_cluster/health?filter_path=status", &[("Accept-Encoding", "gzip")], b"").await;
    assert_eq!(r.header("content-encoding"), Some("gzip"));
    let mut text = String::new();
    flate2::read::GzDecoder::new(&r.body[..]).read_to_string(&mut text).unwrap();
    assert_eq!(text, r#"{"status":"green"}"#);
    let r = send(t.addr, "GET", "/_cluster/health?filter_path=status", &[("Accept-Encoding", "gzip;q=0")], b"").await;
    assert_eq!((r.header("content-encoding"), r.text()), (None, r#"{"status":"green"}"#.to_string()));
    // Indices with a replica from here on: the health is yellow.
    let r = send(t.addr, "PUT", "/xzipped", &[json, ("Content-Encoding", "x-gzip")], &gzip(b"{}")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut d = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    d.write_all(br#"{"f":2}"#).unwrap();
    let r = send(t.addr, "PUT", "/broken/_doc/2", &[json, ("Content-Encoding", "deflate")], &d.finish().unwrap()).await;
    assert_eq!(r.status, 201, "{}", r.text());

    let gz = [json, ("Content-Encoding", "gzip")];
    let r = send(t.addr, "PUT", "/broken/_doc/1", &gz, &gzip(br#"{"f":1}"#)[..10]).await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains(r#""type":"parse_exception","reason":"request body is required""#), "{}", r.text());
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    s.write_all(&request("PUT", "/broken/_doc/1", &gz, b"not gzip at all")).await.unwrap();
    assert!(until_closed(&mut s).await.is_empty());

    let get = send(t.addr, "GET", "/", &[], b"").await;
    let head = send(t.addr, "HEAD", "/", &[("Accept-Encoding", "gzip")], b"").await;
    assert_eq!((head.status, head.header("content-encoding")), (200, None));
    assert_eq!(head.header("content-length").map(|l| l.parse::<usize>().unwrap()), Some(get.body.len()));
    let docs: String = (0..400).map(|i| format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"text\":\"{}\"}}\n", "lorem ipsum ".repeat(30))).collect();
    let r = send(t.addr, "POST", "/big/_bulk?refresh=true", &[("Content-Type", "application/x-ndjson")], docs.as_bytes()).await;
    assert_eq!(r.status, 200);
    let plain = send(t.addr, "GET", "/big/_search?size=400", &[], b"").await;
    assert!(plain.body.len() > 64 * 1024);
    let zipped = send(t.addr, "GET", "/big/_search?size=400", &[("Accept-Encoding", "gzip")], b"").await;
    assert_eq!(zipped.header("content-encoding"), Some("gzip"));
    let mut text = Vec::new();
    flate2::read::GzDecoder::new(&zipped.body[..]).read_to_end(&mut text).unwrap();
    // The same answer (`took` may differ by a digit).
    let hits = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).unwrap()["hits"].clone();
    assert_eq!(hits(&text), hits(&plain.body));
}

/// Everything the server sends on `s` until it closes the connection.
async fn until_closed(s: &mut TcpStream) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await.expect("the server closes the connection").unwrap();
    out
}

#[tokio::test]
async fn body_limit() {
    let t = start(NodeConfig { default_cluster: Some("dev".into()), max_body_bytes: 1024, ..NodeConfig::default() }, ListenOptions::default()).await;
    // As Elasticsearch: an empty "413 Request Entity Too Large", and the connection closes.
    let expect_413 = |raw: Vec<u8>| {
        let text = String::from_utf8_lossy(&raw).into_owned();
        assert!(text.starts_with("HTTP/1.1 413 Request Entity Too Large\r\n"), "{text}");
        assert!(text.to_ascii_lowercase().contains("\r\nconnection: close\r\n"), "{text}");
        assert!(text.to_ascii_lowercase().contains("\r\ncontent-length: 0\r\n"), "{text}");
        assert!(text.ends_with("\r\n\r\n"), "no body: {text}");
    };
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    s.write_all(&request("PUT", "/big", &[("Content-Type", "application/json")], &vec![b' '; 4096])).await.unwrap();
    expect_413(until_closed(&mut s).await);
    // A chunked body found too long while reading.
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    let chunk = vec![b' '; 800];
    let mut raw = b"POST /_search HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for _ in 0..2 {
        raw.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        raw.extend_from_slice(&chunk);
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(b"0\r\n\r\n");
    s.write_all(&raw).await.unwrap();
    expect_413(until_closed(&mut s).await);
    // A small gzip body that inflates past the limit.
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&vec![b' '; 10_000]).unwrap();
    let mut s = TcpStream::connect(t.addr).await.unwrap();
    s.write_all(&request("POST", "/_search", &[("Content-Type", "application/json"), ("Content-Encoding", "gzip")], &z.finish().unwrap())).await.unwrap();
    expect_413(until_closed(&mut s).await);
}

/// A node whose one cluster `dev` has an in-flight body budget of `bytes`.
async fn budgeted(bytes: usize) -> (Arc<search_server::Node>, std::net::SocketAddr) {
    let catalog = Arc::new(search_server::StaticCatalog::new());
    let mut spec = search_server::ClusterSpec::new("dev");
    spec.max_in_flight_bytes = Some(bytes);
    catalog.insert(spec);
    let node = search_server::Node::new(catalog, Arc::new(search_server::MemoryStores::new()), NodeConfig { default_cluster: Some("dev".into()), ..NodeConfig::default() });
    let (addr, _task) = search_server::spawn("127.0.0.1:0", node.clone(), ListenOptions::default()).await.unwrap();
    (node, addr)
}

/// A cluster's in-flight body budget counts every way a body arrives: a stalled chunked upload
/// holds what it sent, so another chunk, a declared body, or a small gzip body that inflates past
/// what's left is refused with 429; a closed upload gives its bytes back, and alone the inflating
/// body runs.
#[tokio::test]
async fn bodies_in_flight_hold_the_clusters_byte_budget() {
    let (node, addr) = budgeted(200_000).await;
    let node = &node;
    let in_flight = || node.get_loaded("dev").map_or(0, |l| l.bytes_in_flight());
    let wait = |want: fn(usize) -> bool, what: &'static str| async move {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !want(node.get_loaded("dev").map_or(0, |l| l.bytes_in_flight())) {
            assert!(std::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let head = b"POST /_bulk HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n";
    let mut raw = head.to_vec();
    raw.extend_from_slice(format!("{:x}\r\n{}\r\n", 150_000, " ".repeat(150_000)).as_bytes());
    let mut first = TcpStream::connect(addr).await.unwrap();
    first.write_all(&raw).await.unwrap();
    wait(|n| n >= 150_000, "the first chunk is reserved").await;
    let mut second = TcpStream::connect(addr).await.unwrap();
    second.write_all(&raw).await.unwrap();
    let r = String::from_utf8_lossy(&until_closed(&mut second).await).into_owned();
    assert!(r.starts_with("HTTP/1.1 429 "), "{r}");
    assert!(r.contains("es_rejected_execution_exception") && r.contains("max_coordinating_and_primary_bytes=200000"), "{r}");
    let r = send(addr, "POST", "/_bulk", &[("Content-Type", "application/x-ndjson")], &[b' '; 150_000]).await;
    assert_eq!(r.status, 429, "{}", r.text());
    // A 1 kB gzip body that inflates to 1 MB doesn't fit in what's left.
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&vec![b' '; 1 << 20]).unwrap();
    let z = z.finish().unwrap();
    assert!(z.len() < 5000);
    let gz = [("Content-Type", "application/json"), ("Content-Encoding", "gzip")];
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&request("POST", "/_search", &gz, &z)).await.unwrap();
    let r = String::from_utf8_lossy(&until_closed(&mut s).await).into_owned();
    assert!(r.starts_with("HTTP/1.1 429 "), "{r}");
    assert_eq!(in_flight(), 150_000);
    drop(first);
    wait(|n| n == 0, "a closed upload gives its bytes back").await;
    // Alone, the same body inflates (and only its output stays reserved while it runs).
    let r = send(addr, "POST", "/_search", &gz, &z).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(in_flight(), 0);
}

/// A cluster's CORS settings (`http.cors.*` with Elasticsearch's semantics): a browser's
/// preflight, which carries no credentials, is answered from them before authentication and
/// without waking the cluster; every answer to an allowed origin carries the CORS headers (a 401
/// included, so a page can read it); an authenticated request from another origin gets an empty
/// 403, and an unauthenticated one its 401 without CORS headers; a cluster without CORS answers a
/// preflight like any request.
#[tokio::test]
async fn cors_preflights_are_answered_before_authentication() {
    let t = start(NodeConfig { domain: Some("search.test".into()), ..NodeConfig::default() }, ListenOptions::default()).await;
    let cors = search_server::cors::Cors::new(&["https://shop.example".into()], None, None, None).unwrap();
    t.catalog.insert(search_server::ClusterSpec { cors: Some(Arc::new(cors)), ..search_server::ClusterSpec::new("c1").with_password("pw1") });
    let addr = t.addr;
    let raw = |text: String| async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(text.as_bytes()).await.unwrap();
        read_response(&mut s, &mut Vec::new(), false).await
    };
    let preflight = |cluster: &str, origin: &str| {
        format!("OPTIONS /products/_search HTTP/1.1\r\nHost: {cluster}.search.test:9200\r\nOrigin: {origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization,content-type\r\n\r\n")
    };
    let all = |r: &Resp, name: &str| r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let r = raw(preflight("c1", "https://shop.example")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("access-control-allow-origin"), Some("https://shop.example"));
    assert_eq!(r.header("vary"), Some("origin"));
    assert_eq!(all(&r, "access-control-allow-methods"), ["GET", "POST", "PUT", "DELETE", "OPTIONS", "HEAD"]);
    assert!(all(&r, "access-control-allow-headers").contains(&"Authorization".to_string()));
    assert_eq!(r.header("access-control-max-age"), Some("1728000"));
    assert!(t.node.loaded().is_empty(), "a preflight doesn't wake the cluster");
    let r = raw(preflight("c1", "https://evil.example")).await;
    assert_eq!((r.status, r.header("access-control-allow-origin"), r.body.len()), (403, None, 0));
    // c2 has no CORS: the preflight is an unauthenticated request like any other.
    let r = raw(preflight("c2", "https://shop.example")).await;
    assert_eq!((r.status, r.header("access-control-allow-origin")), (401, None));

    let get = |origin: &str, auth: &str| format!("GET / HTTP/1.1\r\nHost: c1.search.test\r\nOrigin: {origin}\r\n{auth}\r\n");
    let ok = format!("Authorization: {}\r\n", basic("elastic", "pw1"));
    let wrong = format!("Authorization: {}\r\n", basic("elastic", "nope"));
    let r = raw(get("https://shop.example", &ok)).await;
    assert_eq!((r.status, r.header("access-control-allow-origin"), r.header("access-control-expose-headers")), (200, Some("https://shop.example"), Some("X-elastic-product,X-Roll-Experiment,X-Roll-Variant")));
    let r = raw(get("https://shop.example", &wrong)).await;
    assert_eq!((r.status, r.header("access-control-allow-origin")), (401, Some("https://shop.example")));
    let r = raw(get("https://evil.example", &ok)).await;
    assert_eq!((r.status, r.header("access-control-allow-origin"), r.body.len()), (403, None, 0));
    let r = raw(get("https://evil.example", &wrong)).await;
    assert_eq!((r.status, r.header("access-control-allow-origin")), (401, None));
    // The cluster shows them as Elasticsearch's node settings.
    let r = raw(format!("GET /_nodes/settings?flat_settings=true HTTP/1.1\r\nHost: c1.search.test\r\n{ok}\r\n")).await;
    assert!(r.text().contains(r#""http.cors.allow-origin":"https://shop.example""#), "{}", r.text());
}

#[tokio::test]
async fn the_nodes_service_token_file_signs_in_only_to_the_clusters_it_names() {
    use base64::Engine;
    let conf = tempfile::tempdir().unwrap();
    let secret = "file-token-secret-1";
    let line = format!("elastic/fleet-server/t1:{}\n", search_es::xpack::security::hash_password(secret));
    std::fs::write(conf.path().join("service_tokens"), line).unwrap();
    let token = base64::engine::general_purpose::STANDARD.encode([&[0u8, 1, 0, 1][..], format!("elastic/fleet-server/t1:{secret}").as_bytes()].concat());
    // A `_` would split the Bearer token into a cluster name and a secret.
    assert!(!token.contains('_'));
    let node_settings = vec![
        ("path.conf".to_string(), conf.path().to_string_lossy().into_owned()),
        (search_server::node::FILE_SERVICE_TOKEN_CLUSTERS.to_string(), "c1".to_string()),
    ];
    let t = start(NodeConfig { domain: Some("search.test".into()), node_settings, ..NodeConfig::default() }, ListenOptions::default()).await;
    let addr = t.addr;
    let authenticate = |cluster: &str| {
        let raw = format!("GET /_security/_authenticate HTTP/1.1\r\nHost: {cluster}.search.test\r\nAuthorization: Bearer {token}\r\n\r\n");
        async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(raw.as_bytes()).await.unwrap();
            read_response(&mut s, &mut Vec::new(), false).await
        }
    };
    let r = authenticate("c1").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"elastic/fleet-server\""), "{}", r.text());
    // The same node's other tenant doesn't take it, and doesn't see the setting.
    assert_eq!(authenticate("c2").await.status, 401);
    let r = send(t.addr, "GET", "/_cluster/settings?include_defaults&flat_settings", &[("Authorization", &basic("c2", "pw2"))], b"").await;
    assert_eq!(r.status, 200);
    assert!(!r.text().contains("service_token_file"), "{}", r.text());
}

#[tokio::test]
async fn tls_with_sni_routing() {
    let cert = rcgen::generate_simple_self_signed(vec!["c1.search.test".to_string(), "c2.search.test".to_string()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_pem = cert.signing_key.serialize_pem();
    let acceptor = search_server::net::tls_acceptor(cert_pem.as_bytes(), key_pem.as_bytes()).unwrap();
    let t = start(NodeConfig { domain: Some("search.test".into()), ..NodeConfig::default() }, ListenOptions { tls: Some(acceptor), ..ListenOptions::default() }).await;

    use tokio_rustls::rustls;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
    let tcp = TcpStream::connect(t.addr).await.unwrap();
    let server_name = rustls::pki_types::ServerName::try_from("c2.search.test").unwrap();
    let mut tls = connector.connect(server_name, tcp).await.unwrap();
    let r = send_on(&mut tls, "GET", "/", &[("Authorization", &basic("elastic", "pw2"))], b"").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"cluster_name\" : \"c2\""));
}

#[tokio::test]
async fn stalled_bodies_hold_no_permit_and_time_out() {
    let catalog = Arc::new(search_server::StaticCatalog::new());
    let mut spec = search_server::ClusterSpec::new("dev");
    spec.max_in_flight = 1;
    catalog.insert(spec);
    let node = search_server::Node::new(catalog, Arc::new(search_server::MemoryStores::new()), NodeConfig { default_cluster: Some("dev".into()), ..NodeConfig::default() });
    let opts = ListenOptions { body_timeouts: Some((Duration::from_millis(300), Duration::from_secs(5))), ..ListenOptions::default() };
    let (addr, _task) = search_server::spawn("127.0.0.1:0", node.clone(), opts).await.unwrap();
    // Three uploads announce a body and stall: with one permit and a queue of one, they would
    // have locked everyone else out if they held permits while reading.
    let mut stalled = Vec::new();
    for _ in 0..3 {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"PUT /x HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{").await.unwrap();
        stalled.push(s);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r = send(addr, "GET", "/_cluster/health?filter_path=status", &[], b"").await;
    assert_eq!(r.status, 200, "{}", r.text());
    // Each stalled upload then gets a timeout and the connection is closed.
    for s in &mut stalled {
        let mut buf = Vec::new();
        let r = tokio::time::timeout(Duration::from_secs(5), read_response(s, &mut buf, false)).await.expect("answered");
        assert_eq!(r.status, 408);
        assert_eq!(r.header("connection"), Some("close"));
    }
    assert_eq!(node.get_loaded("dev").unwrap().in_flight(), 0);
}

/// Every way to name a cluster and prove access, and every way to fail, with Elasticsearch's
/// 401 shape (`security_exception`, `WWW-Authenticate` with Basic, Bearer and ApiKey).
#[tokio::test]
async fn auth_matrix() {
    use base64::Engine;
    let t = start(NodeConfig { domain: Some("search.test".into()), ..NodeConfig::default() }, ListenOptions::default()).await;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    // c3: a user-bound credential, an API key id and a hashed secret.
    let mut spec = search_server::ClusterSpec::new("c3");
    spec.credentials.push(search_server::Credential::password("bobpw").for_user("bob"));
    spec.credentials.push(search_server::Credential::hashed(search_server::secret_hash("keysecret")).for_api_key("k1"));
    t.catalog.insert(spec);
    let name = |r: &Resp| r.text().split("\"cluster_name\" : \"").nth(1).map(|s| s.split('"').next().unwrap().to_string());
    let host = |h: &'static str| ("Host", h);
    let ok_cases: Vec<(Vec<(&str, String)>, &str)> = vec![
        (vec![("Authorization", basic("c1", "pw1"))], "c1"),
        (vec![("Authorization", basic("anyone@c1", "pw1"))], "c1"),
        (vec![("Authorization", format!("ApiKey {}", b64("c2:pw2")))], "c2"),
        (vec![("Authorization", "Bearer c2_pw2".to_string())], "c2"),
        (vec![("Authorization", "bearer c2_pw2".to_string())], "c2"),
        (vec![("Authorization", basic("bob@c3", "bobpw"))], "c3"),
        (vec![("Authorization", format!("ApiKey {}", b64("k1@c3:keysecret")))], "c3"),
    ];
    for (headers, want) in &ok_cases {
        let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let r = send(t.addr, "GET", "/", &h, b"").await;
        assert_eq!((r.status, name(&r).as_deref()), (200, Some(*want)), "{headers:?}: {}", r.text());
    }
    // Host label routing (the TLS SNI label works the same; see tls_with_sni_routing).
    for (auth, h) in [(basic("elastic", "pw2"), "c2.search.test"), ("Bearer pw1".to_string(), "c1.search.test:443")] {
        let mut s = TcpStream::connect(t.addr).await.unwrap();
        let raw = format!("GET / HTTP/1.1\r\nHost: {h}\r\nAuthorization: {auth}\r\n\r\n");
        s.write_all(raw.as_bytes()).await.unwrap();
        let r = read_response(&mut s, &mut Vec::new(), false).await;
        assert_eq!(r.status, 200, "{h}: {}", r.text());
    }
    let _ = host;
    let fail_cases: Vec<(Vec<(&str, String)>, &str)> = vec![
        (vec![], "missing authentication credentials for REST request [/_search]"),
        (vec![("Authorization", "Digest abc".to_string())], "missing authentication credentials for REST request [/_search]"),
        (vec![("Authorization", "Basic %%%".to_string())], "invalid basic authentication header encoding"),
        (vec![("Authorization", format!("Basic {}", b64("nocolon")))], "invalid basic authentication header value"),
        (vec![("Authorization", "ApiKey %%%".to_string())], "unable to authenticate with provided credentials and anonymous access is not allowed for this request"),
        (vec![("Authorization", basic("c1", "pw2"))], "unable to authenticate user [c1] for REST request [/_search]"),
        // Another tenant's password, an unknown cluster: the same answer.
        (vec![("Authorization", basic("c2", "pw1"))], "unable to authenticate user [c2] for REST request [/_search]"),
        (vec![("Authorization", basic("nosuch", "pw1"))], "unable to authenticate user [nosuch] for REST request [/_search]"),
        (vec![("Authorization", basic("alice@c3", "bobpw"))], "unable to authenticate user [alice@c3] for REST request [/_search]"),
        (vec![("Authorization", format!("ApiKey {}", b64("k1@c3:wrong")))], "unable to authenticate with provided credentials and anonymous access is not allowed for this request"),
        (vec![("Authorization", format!("ApiKey {}", b64("k2@c3:keysecret")))], "unable to authenticate with provided credentials and anonymous access is not allowed for this request"),
        (vec![("Authorization", "Bearer c1_wrong".to_string())], "unable to authenticate with provided credentials and anonymous access is not allowed for this request"),
        (vec![("Authorization", "Bearer nounderscore".to_string())], "unable to authenticate with provided credentials and anonymous access is not allowed for this request"),
        (vec![("Authorization", "Bearer ".to_string())], "missing authentication credentials for REST request [/_search]"),
    ];
    for (headers, reason) in &fail_cases {
        let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let r = send(t.addr, "GET", "/_search", &h, b"").await;
        assert_eq!(r.status, 401, "{headers:?}: {}", r.text());
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["error"]["type"], "security_exception", "{v}");
        assert_eq!(v["error"]["reason"], *reason, "{headers:?}");
        assert_eq!(v["error"]["root_cause"][0]["type"], "security_exception");
        assert_eq!(
            v["error"]["header"]["WWW-Authenticate"],
            serde_json::json!(["Basic realm=\"security\", charset=\"UTF-8\"", "Bearer realm=\"security\"", "ApiKey"])
        );
        let challenges: Vec<&str> = r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("www-authenticate")).map(|(_, v)| v.as_str()).collect();
        assert_eq!(challenges, ["Basic realm=\"security\", charset=\"UTF-8\"", "Bearer realm=\"security\"", "ApiKey"]);
        assert_eq!(r.header("X-Elastic-Product"), Some("Elasticsearch"));
        assert_eq!(v["status"], 401);
    }
    // Byte for byte as Elasticsearch 9.5.5 answers (security on).
    let www = r#""header":{"WWW-Authenticate":["Basic realm=\"security\", charset=\"UTF-8\"","Bearer realm=\"security\"","ApiKey"]}"#;
    let expect = |reason: &str, extra: &str, caused: &str| {
        format!(
            r#"{{"error":{{"root_cause":[{{"type":"security_exception","reason":"{reason}"{extra},{www}}}],"type":"security_exception","reason":"{reason}"{extra}{caused},{www}}},"status":401}}"#
        )
    };
    let cases = [
        (format!("ApiKey {}", b64("k1:wrong")), expect(ANON, r#","additional_unsuccessful_credentials":"API key: unable to find apikey with id k1""#, "")),
        ("Bearer abc".to_string(), expect(ANON, r#","additional_unsuccessful_credentials":"oauth2 token: invalid token""#, "")),
        (
            "Basic %%%".to_string(),
            expect("invalid basic authentication header encoding", "", r#","caused_by":{"type":"illegal_argument_exception","reason":"Illegal base64 character 25"}"#),
        ),
    ];
    for (h, want) in cases {
        let r = send(t.addr, "GET", "/_search", &[("Authorization", &h)], b"").await;
        assert_eq!(r.text(), want, "{h}");
    }
    // Nothing was loaded for the failed attempts on unknown clusters.
    assert!(!t.node.loaded().contains(&"nosuch".to_string()));
    // The tenants are isolated.
    send(t.addr, "PUT", "/only-in-c1", &[("Authorization", &basic("c1", "pw1"))], b"").await;
    let r = send(t.addr, "HEAD", "/only-in-c1", &[("Authorization", &basic("c2", "pw2"))], b"").await;
    assert_eq!(r.status, 404);
}

const ANON: &str = "unable to authenticate with provided credentials and anonymous access is not allowed for this request";

/// Users, API keys and access tokens of a cluster's own security authenticate through the node
/// (`<user>@<cluster>`, `<key id>@<cluster>`, or routed by host), as their principal.
#[tokio::test]
async fn native_users_api_keys_and_tokens() {
    use base64::Engine;
    let t = start(NodeConfig { domain: Some("search.test".into()), ..NodeConfig::default() }, ListenOptions::default()).await;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let owner = basic("c1", "pw1");
    let json = |r: &Resp| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    let ct = ("Content-Type", "application/json");
    // `send` names `localhost`; routing by host needs the request's only Host header.
    async fn by_host(addr: std::net::SocketAddr, path: &str, auth: &str) -> Resp {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let raw = format!("GET {path} HTTP/1.1\r\nHost: c1.search.test\r\nAuthorization: {auth}\r\n\r\n");
        s.write_all(raw.as_bytes()).await.unwrap();
        read_response(&mut s, &mut Vec::new(), false).await
    }
    let r = send(t.addr, "PUT", "/_security/role/reader", &[("Authorization", &owner), ct], br#"{"cluster":["monitor","manage_own_api_key"],"indices":[{"names":["logs*"],"privileges":["read"]}]}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send(t.addr, "PUT", "/_security/user/alice", &[("Authorization", &owner), ct], br#"{"password":"alicepw1","roles":["reader"]}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // A native user, qualified by cluster or routed by host.
    let alice = basic("alice@c1", "alicepw1");
    let r = send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &alice)], b"").await;
    assert_eq!((r.status, json(&r)["username"].as_str()), (200, Some("alice")), "{}", r.text());
    assert_eq!(json(&r)["authentication_realm"]["type"], "native");
    let r = by_host(t.addr, "/_security/_authenticate", &basic("alice", "alicepw1")).await;
    assert_eq!((r.status, json(&r)["username"].as_str()), (200, Some("alice")), "{}", r.text());
    // Authorized by its roles: no index creation.
    let r = send(t.addr, "PUT", "/logs-1", &[("Authorization", &alice)], b"").await;
    assert_eq!((r.status, json(&r)["error"]["type"].as_str()), (403, Some("security_exception")), "{}", r.text());
    // A wrong password and another cluster's user fail like unknown credentials.
    for (u, p) in [("alice@c1", "nope"), ("alice@c2", "alicepw1")] {
        let r = send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &basic(u, p))], b"").await;
        assert_eq!(r.status, 401, "{u}: {}", r.text());
    }
    // `elastic` without a password of its own is the dev-mode owner: never through the node.
    let r = send(t.addr, "GET", "/", &[("Authorization", &basic("elastic@c1", "anything"))], b"").await;
    assert_eq!(r.status, 401, "{}", r.text());
    // An API key the user created.
    let r = send(t.addr, "POST", "/_security/api_key", &[("Authorization", &alice), ct], br#"{"name":"k"}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let key = json(&r);
    let (id, secret) = (key["id"].as_str().unwrap().to_string(), key["api_key"].as_str().unwrap().to_string());
    let r = send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &format!("ApiKey {}", b64(&format!("{id}@c1:{secret}"))))], b"").await;
    assert_eq!((r.status, json(&r)["api_key"]["id"].as_str()), (200, Some(id.as_str())), "{}", r.text());
    let r = send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &format!("ApiKey {}", b64(&format!("{id}@c1:wrong"))))], b"").await;
    assert_eq!(r.status, 401, "{}", r.text());
    // An access token, routed by host.
    let r = send(t.addr, "POST", "/_security/oauth2/token", &[("Authorization", &owner), ct], br#"{"grant_type":"password","username":"alice","password":"alicepw1"}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let token = json(&r)["access_token"].as_str().unwrap().to_string();
    let r = by_host(t.addr, "/_security/_authenticate", &format!("Bearer {token}")).await;
    assert_eq!((r.status, json(&r)["username"].as_str()), (200, Some("alice")), "{}", r.text());
}

/// Passwords of a cluster's own users are checked a few at a time: an address with many wrong ones waits, while who is known is
/// answered from there as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_with_many_wrong_passwords_waits() {
    use base64::Engine;
    let t = start(NodeConfig::default(), ListenOptions::default()).await;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let (owner, ct) = (basic("c1", "pw1"), ("Content-Type", "application/json"));
    let mut hash = [0u8; 32];
    roll_crypto::kdf::pbkdf2(roll_crypto::kdf::Prf::Sha512, b"alicepw1", b"0123456789abcdef", 200_000, &mut hash);
    let dear = format!("{{PBKDF2}}200000${}${}", b64(b"0123456789abcdef"), b64(&hash));
    for (user, body) in [("alice", serde_json::json!({ "password_hash": dear, "roles": [] })), ("bob", serde_json::json!({ "password": "bobspw1", "roles": [] }))] {
        let r = send(t.addr, "PUT", &format!("/_security/user/{user}"), &[("Authorization", &owner), ct], body.to_string().as_bytes()).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let ask = |user: &str, password: &str| {
        let auth = basic(&format!("{user}@c1"), password);
        async move { send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &auth)], b"").await }
    };
    // Many clients of one user at once, whose password is checked for the first time.
    let first: Vec<_> = (0..100).map(|_| tokio::spawn(ask("alice", "alicepw1"))).collect();
    for r in first {
        let r = r.await.unwrap();
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let mut wrong = 0;
    let refused = loop {
        let r = ask("alice", &format!("wrong{wrong}")).await;
        if r.status != 401 {
            break r;
        }
        wrong += 1;
        assert!(wrong < 1000, "still checked");
    };
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert!(refused.header("Retry-After").is_some_and(|s| (1..=60).contains(&s.parse::<u64>().unwrap())));
    assert!(wrong >= 4, "a few mistakes are nothing: {wrong}");
    // The password that was right is, and the cluster's own credentials are too; another has to wait.
    assert_eq!(ask("alice", "alicepw1").await.status, 200);
    assert_eq!(send(t.addr, "GET", "/", &[("Authorization", &owner)], b"").await.status, 200);
    assert_eq!(ask("bob", "bobspw1").await.status, 429);
}

/// `serve_until` stops accepting, lets the request in flight finish (its connection then
/// closes) and returns once every connection is gone.
#[tokio::test]
async fn graceful_shutdown_finishes_requests_in_flight() {
    let catalog = Arc::new(search_server::StaticCatalog::new());
    let mut spec = search_server::ClusterSpec::new("c1").with_password("pw1");
    spec.max_in_flight = 1;
    catalog.insert(spec);
    let node = search_server::Node::new(catalog, Arc::new(search_server::MemoryStores::new()), NodeConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = search_server::Shutdown::new();
    let server = tokio::spawn(search_server::serve_until(listener, node.clone(), ListenOptions::default(), shutdown.clone()));
    let auth = basic("c1", "pw1");
    // An idle keep-alive connection, and a request held behind the cluster's only permit.
    let mut idle = TcpStream::connect(addr).await.unwrap();
    assert_eq!(send_on(&mut idle, "GET", "/", &[("Authorization", &auth)], b"").await.status, 200);
    // A connection that has sent nothing yet (a pool's pre-connect, a TCP health check) is
    // closed at once too, not waited for.
    let mut silent = TcpStream::connect(addr).await.unwrap();
    let mut r = search_es::EsRequest::new("GET", "/");
    r.headers.push(("authorization".into(), auth.clone()));
    let held = node.admit(&r, None).await.unwrap();
    let auth2 = auth.clone();
    let in_flight = tokio::spawn(async move { send(addr, "GET", "/_cluster/health", &[("Authorization", &auth2)], b"").await.status });
    tokio::time::sleep(Duration::from_millis(100)).await;
    shutdown.trigger();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!server.is_finished(), "waits for the request in flight");
    // New connections are refused (the listener is closed).
    assert!(TcpStream::connect(addr).await.is_err());
    drop(held);
    assert_eq!(in_flight.await.unwrap(), 200);
    tokio::time::timeout(Duration::from_secs(5), server).await.expect("server stops").unwrap().unwrap();
    // The idle keep-alive connection was closed.
    let mut buf = [0u8; 1];
    use tokio::io::AsyncReadExt;
    assert_eq!(idle.read(&mut buf).await.unwrap_or(0), 0);
    assert_eq!(silent.read(&mut buf).await.unwrap_or(0), 0);
}

/// Holding a connection costs a request the node sees: one that sends nothing, one whose first
/// head never ends, and an HTTP/2 connection with no call open (its pings answered, as every
/// HTTP/2 stack does) are each closed at the idle bound.
#[tokio::test]
async fn idle_connections_close_at_the_idle_bound() {
    use tokio::io::AsyncReadExt;
    let t = start(NodeConfig::default(), ListenOptions { idle_timeout: Some(Duration::from_millis(300)), ..ListenOptions::default() }).await;
    let closed = |mut s: TcpStream| async move {
        let mut buf = [0u8; 64];
        tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await.expect("closed within the bound").unwrap_or(0)
    };
    let silent = TcpStream::connect(t.addr).await.unwrap();
    let mut trickle = TcpStream::connect(t.addr).await.unwrap();
    trickle.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n").await.unwrap();
    let io = TcpStream::connect(t.addr).await.unwrap();
    let (mut h2, conn) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), hyper_util::rt::TokioIo::new(io)).await.unwrap();
    let conn = tokio::spawn(conn);
    // Usable until then (HTTP/2 carries gRPC only: a REST request is gRPC's 415).
    let r = h2.send_request(hyper::Request::get(format!("http://{}/", t.addr)).body(http_body_util::Empty::<bytes::Bytes>::new()).unwrap()).await.unwrap();
    assert_eq!(r.status().as_u16(), 415);
    assert_eq!((closed(silent).await, closed(trickle).await), (0, 0));
    tokio::time::timeout(Duration::from_secs(5), conn).await.expect("the HTTP/2 connection closed within the bound").unwrap().unwrap();
}

/// A cluster's `jwt` realm, end to end through its own address: an IdP's signed token with a
/// group claim signs a service in, and the role its mapping gives reads an index and nothing
/// more; tokens for another audience, expired, unsigned or from a key the IdP doesn't publish
/// are refused, and a `kid` the keys lack never makes the node fetch them per request; a mapping's
/// change applies to the next request; another cluster and the shared address take no JWT.
#[tokio::test]
async fn a_jwt_realm_signs_services_in_by_their_identity_providers_tokens() {
    use base64::Engine;
    use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let pair = |rng: &roll_crypto::ring::rand::SystemRandom| {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, rng).unwrap();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), rng).unwrap()
    };
    let (k1, k2) = (pair(&rng), pair(&rng));
    let point = k1.public_key().as_ref();
    let jwks = serde_json::json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string();
    // The IdP's keys on loopback (the node may reach private addresses only by its operator's
    // setting), counting fetches.
    let fetches = Arc::new(AtomicUsize::new(0));
    let idp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let idp_addr = idp.local_addr().unwrap();
    let (served, f) = (jwks.clone(), fetches.clone());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = idp.accept().await {
            f.fetch_add(1, Ordering::SeqCst);
            let body = served.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await;
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let sign = |key: &EcdsaKeyPair, kid: &str, claims: serde_json::Value| {
        let si = format!("{}.{}", b64(serde_json::json!({ "alg": "ES256", "typ": "JWT", "kid": kid }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let sig = key.sign(&roll_crypto::ring::rand::SystemRandom::new(), si.as_bytes()).unwrap();
        format!("{si}.{}", b64(sig.as_ref()))
    };
    let claims = |aud: &str, exp: i64| serde_json::json!({ "iss": "https://idp.test", "aud": aud, "sub": "svc-indexer", "groups": ["readers"], "iat": now - 10, "exp": exp });
    let good = sign(&k1, "k1", claims("search", now + 600));

    let node_settings = vec![(search_es::xpack::security::jwt::ALLOW_PRIVATE.to_string(), "true".to_string())];
    let t = start(NodeConfig { domain: Some("search.test".into()), node_settings, unsealed_secrets: true, ..NodeConfig::default() }, ListenOptions::default()).await;
    let addr = t.addr;
    let call = |cluster: &str, method: &str, path: &str, auth: String, body: &str| {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: {cluster}.search.test\r\nAuthorization: {auth}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(raw.as_bytes()).await.unwrap();
            read_response(&mut s, &mut Vec::new(), false).await
        }
    };
    let owner = || basic("c1", "pw1");
    let realm = serde_json::json!({
        "type": "jwt", "order": 1, "allowed_issuer": "https://idp.test", "allowed_audiences": ["search"],
        "allowed_signature_algorithms": ["ES256"], "pkc_jwkset_path": format!("http://{idp_addr}/jwks"),
        "claims": { "principal": "sub", "groups": "groups" }, "client_authentication.type": "none",
    });
    for (method, path, body) in [
        ("PUT", "/_roll/security/realm/idp", realm.to_string()),
        ("PUT", "/_security/role/logs_reader", r#"{"indices":[{"names":["logs-*"],"privileges":["read"]}]}"#.to_string()),
        ("PUT", "/_security/role_mapping/idp_readers", r#"{"enabled":true,"roles":["logs_reader"],"rules":{"all":[{"field":{"realm.name":"idp"}},{"field":{"groups":"readers"}}]}}"#.to_string()),
        ("PUT", "/logs-1/_doc/1?refresh=true", r#"{"m":"hello"}"#.to_string()),
    ] {
        let r = call("c1", method, path, owner(), &body).await;
        assert!(r.status < 300, "{method} {path}: {} {}", r.status, r.text());
    }
    let r = call("c1", "GET", "/_security/realm/idp".replace("/_security", "/_roll/security").as_str(), owner(), "").await;
    assert!(r.text().contains("\"pkc_jwkset_path\""), "{}", r.text());

    let bearer = |t: &str| format!("Bearer {t}");
    let r = call("c1", "GET", "/logs-1/_count", bearer(&good), "").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"count\":1"), "{}", r.text());
    let r = call("c1", "GET", "/_security/_authenticate", bearer(&good), "").await;
    assert!(r.text().contains("\"username\":\"svc-indexer\"") && r.text().contains("\"roles\":[\"logs_reader\"]") && r.text().contains("{\"name\":\"idp\",\"type\":\"jwt\"}"), "{}", r.text());
    assert_eq!(call("c1", "PUT", "/logs-1/_doc/2", bearer(&good), r#"{"m":"x"}"#).await.status, 403, "the mapped role only reads");
    assert_eq!(fetches.load(Ordering::SeqCst), 1, "the keys were fetched once");

    let unsigned = format!("{}.{}.", b64(br#"{"alg":"none","typ":"JWT"}"#), b64(claims("search", now + 600).to_string().as_bytes()));
    for (why, token) in [
        ("another audience", sign(&k1, "k1", claims("other", now + 600))),
        ("expired", sign(&k1, "k1", claims("search", now - 120))),
        ("alg none", unsigned),
        ("a key the IdP doesn't publish", sign(&k2, "k2", claims("search", now + 600))),
        ("a published kid, another key", sign(&k2, "k1", claims("search", now + 600))),
    ] {
        assert_eq!(call("c1", "GET", "/logs-1/_count", bearer(&token), "").await.status, 401, "{why}");
    }
    for _ in 0..5 {
        call("c1", "GET", "/logs-1/_count", bearer(&sign(&k2, "k9", claims("search", now + 600))), "").await;
    }
    assert_eq!(fetches.load(Ordering::SeqCst), 1, "unknown kids fetch at most once per {:?}", search_es::xpack::security::jwt::REFETCH_MIN);

    // The mapping changes: the same token's next request has no role.
    let r = call("c1", "PUT", "/_security/role_mapping/idp_readers", owner(), r#"{"enabled":true,"roles":["logs_reader"],"rules":{"field":{"groups":"writers"}}}"#).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(call("c1", "GET", "/logs-1/_count", bearer(&good), "").await.status, 403);
    // Another tenant has no such realm; the shared address can't tell whose token it is.
    assert_eq!(call("c2", "GET", "/_security/_authenticate", bearer(&good), "").await.status, 401);
    assert_eq!(send(t.addr, "GET", "/_security/_authenticate", &[("Authorization", &bearer(&good))], b"").await.status, 401);
}
