//! The other signature schemes, end to end: SigV2 (raw requests: headers, presigned URLs,
//! virtual-host style, POST forms) and SigV4a (through the AWS SDK, and raw requests with
//! ECDSA-signed `aws-chunked` bodies and presigned URLs).

mod common;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_s3::primitives::ByteStream;
use common::*;
use s3_proto::sigv4::{self, Request};
use s3_proto::{sigv2, sigv4a};
use std::sync::{Arc, Mutex};

async fn bucket(t: &TestServer, name: &str) {
    t.client.create_bucket().bucket(name).send().await.unwrap();
}

/// A raw SigV2 request: every header given is sent (and `x-amz-*` ones signed).
struct V2<'a> {
    method: &'a str,
    path: &'a str,
    query: &'a str,
    headers: Vec<(&'a str, String)>,
    body: Vec<u8>,
    /// The `Host` header (the server's address by default).
    host: Option<String>,
    secret: &'a str,
}

impl<'a> V2<'a> {
    fn new(method: &'a str, path: &'a str) -> Self {
        Self { method, path, query: "", headers: vec![("date", s3_proto::time::http_date(now_s() * 1000))], body: Vec::new(), host: None, secret: SECRET }
    }

    async fn send(self, t: &TestServer, vhost: Option<&str>) -> reqwest::Response {
        let host = self.host.clone().unwrap_or_else(|| format!("127.0.0.1:{}", t.port));
        let mut headers: Vec<(&str, &str)> = self.headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        headers.push(("host", &host));
        let req = Request { method: self.method, path: self.path, query: self.query, headers: &headers };
        let auth = sigv2::authorization(&req, ACCESS, self.secret, vhost);
        let url = if self.query.is_empty() { format!("{}{}", t.endpoint, self.path) } else { format!("{}{}?{}", t.endpoint, self.path, self.query) };
        let mut r = reqwest::Client::new().request(reqwest::Method::from_bytes(self.method.as_bytes()).unwrap(), url).header("authorization", auth).header("host", host);
        for (k, v) in &self.headers {
            r = r.header(*k, v);
        }
        r.body(self.body).send().await.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv2_header_requests() {
    let t = start().await;
    bucket(&t, "sigv2").await;
    let mut put = V2::new("PUT", "/sigv2/dir/a%20b.txt");
    put.headers.extend([("content-type", "text/plain".to_string()), ("x-amz-meta-who", "s3cmd".to_string()), ("content-md5", b64(&md5(b"hello v2")))]);
    put.body = b"hello v2".to_vec();
    let r = put.send(&t, None).await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let r = V2::new("GET", "/sigv2/dir/a%20b.txt").send(&t, None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-amz-meta-who"], "s3cmd");
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"hello v2");
    // Subresources are signed; other parameters aren't.
    let mut list = V2::new("GET", "/sigv2");
    list.query = "prefix=dir%2F&max-keys=5";
    let r = list.send(&t, None).await;
    assert_eq!(r.status(), 200);
    assert!(r.text().await.unwrap().contains("<Key>dir/a b.txt</Key>"));
    let mut tags = V2::new("GET", "/sigv2/dir/a%20b.txt");
    tags.query = "tagging";
    assert_eq!(tags.send(&t, None).await.status(), 200);
    // x-amz-date instead of Date (s3cmd's way).
    let mut amz = V2::new("HEAD", "/sigv2/dir/a%20b.txt");
    amz.headers = vec![("x-amz-date", s3_proto::time::http_date(now_s() * 1000))];
    assert_eq!(amz.send(&t, None).await.status(), 200);
    // Wrong secret, stale date, unknown key.
    let mut bad = V2::new("GET", "/sigv2/dir/a%20b.txt");
    bad.secret = "wrong";
    assert_eq!(status_code(bad.send(&t, None).await).await, (403, "SignatureDoesNotMatch".into()));
    let mut stale = V2::new("GET", "/sigv2/dir/a%20b.txt");
    stale.headers = vec![("date", s3_proto::time::http_date((now_s() - 3600) * 1000))];
    assert_eq!(status_code(stale.send(&t, None).await).await, (403, "RequestTimeTooSkewed".into()));
    let r = reqwest::Client::new().get(format!("{}/v2/dir/a%20b.txt", t.endpoint)).header("date", s3_proto::time::http_date(now_s() * 1000)).header("authorization", "AWS NOSUCHKEY:c2ln").send().await.unwrap();
    assert_eq!(status_code(r).await, (403, "InvalidAccessKeyId".into()));
    // Deleting, signed the same way.
    assert_eq!(V2::new("DELETE", "/sigv2/dir/a%20b.txt").send(&t, None).await.status(), 204);
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv2_virtual_host_and_presigned() {
    let t = start_with(|c| c.virtual_host_domain = Some("s3.roll.test".into())).await;
    bucket(&t, "vhb").await;
    // The bucket comes from the Host header: it's signed into the resource.
    let mut put = V2::new("PUT", "/k.txt");
    put.host = Some(format!("vhb.s3.roll.test:{}", t.port));
    put.body = b"virtual".to_vec();
    let r = put.send(&t, Some("vhb")).await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let mut wrong = V2::new("GET", "/k.txt");
    wrong.host = Some(format!("vhb.s3.roll.test:{}", t.port));
    assert_eq!(status_code(wrong.send(&t, None).await).await.0, 403, "signed without the bucket");
    // Presigned GET (path style), with a response override.
    let host = format!("127.0.0.1:{}", t.port);
    let headers = [("host", host.as_str())];
    let base = Request { method: "GET", path: "/vhb/k.txt", query: "response-content-type=text%2Fx-roll", headers: &headers };
    let q = format!("{}&{}", base.query, sigv2::presign_query(&base, ACCESS, SECRET, now_s() + 300, None));
    let r = reqwest::get(format!("{}/vhb/k.txt?{q}", t.endpoint)).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/x-roll");
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"virtual");
    let expired = format!("{}&{}", base.query, sigv2::presign_query(&base, ACCESS, SECRET, now_s() - 1, None));
    assert_eq!(status_code(reqwest::get(format!("{}/vhb/k.txt?{expired}", t.endpoint)).await.unwrap()).await, (403, "AccessDenied".into()));
    let tampered = q.replace("text%2Fx-roll", "text%2Fhtml");
    assert_eq!(status_code(reqwest::get(format!("{}/vhb/k.txt?{tampered}", t.endpoint)).await.unwrap()).await, (403, "SignatureDoesNotMatch".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv2_post_policy() {
    let t = start().await;
    bucket(&t, "form").await;
    let policy = b64(serde_json::json!({"expiration": "2099-01-01T00:00:00Z", "conditions": [{"bucket": "form"}, ["starts-with", "$key", "u/"], ["content-length-range", 0, 100]]}).to_string().as_bytes());
    let post = |sig: String| {
        let fields = [("key", "u/${filename}".to_string()), ("AWSAccessKeyId", ACCESS.to_string()), ("policy", policy.clone()), ("signature", sig)];
        let mut b = Vec::new();
        for (k, v) in &fields {
            b.extend_from_slice(format!("--xx\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
        }
        b.extend_from_slice(b"--xx\r\nContent-Disposition: form-data; name=\"file\"; filename=\"v2.txt\"\r\n\r\nform v2\r\n--xx--\r\n");
        reqwest::Client::new().post(format!("{}/form", t.endpoint)).header("content-type", "multipart/form-data; boundary=xx").body(b).send()
    };
    let r = post(sigv2::sign(SECRET, &policy)).await.unwrap();
    assert_eq!(r.status(), 204, "{}", r.text().await.unwrap());
    let got = t.client.get_object().bucket("form").key("u/v2.txt").send().await.unwrap();
    assert_eq!(got.body.collect().await.unwrap().into_bytes().as_ref(), b"form v2");
    assert_eq!(status_code(post(sigv2::sign("wrong", &policy)).await.unwrap()).await, (403, "SignatureDoesNotMatch".into()));
}

/// Records the `Authorization` scheme of each request the SDK sends.
#[derive(Debug, Clone, Default)]
struct SeenAuth(Arc<Mutex<Vec<String>>>);

impl aws_sdk_s3::config::Intercept for SeenAuth {
    fn name(&self) -> &'static str {
        "SeenAuth"
    }

    fn read_before_transmit(
        &self,
        ctx: &aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextRef<'_>,
        _rc: &aws_sdk_s3::config::RuntimeComponents,
        _cfg: &mut aws_sdk_s3::config::ConfigBag,
    ) -> Result<(), aws_sdk_s3::error::BoxError> {
        let auth = ctx.request().headers().get("authorization").unwrap_or_default();
        self.0.lock().unwrap().push(auth.split(' ').next().unwrap_or_default().to_string());
        Ok(())
    }
}

/// Endpoints that ask for SigV4a, as a Multi-Region Access Point's do (path style, any region).
#[derive(Debug)]
struct SigV4aEndpoint(String);

impl aws_sdk_s3::config::endpoint::ResolveEndpoint for SigV4aEndpoint {
    fn resolve_endpoint<'a>(&'a self, params: &'a aws_sdk_s3::config::endpoint::Params) -> aws_sdk_s3::config::endpoint::EndpointFuture<'a> {
        let url = match params.bucket() {
            Some(b) => format!("{}/{b}", self.0),
            None => self.0.clone(),
        };
        let scheme = aws_smithy_types::endpoint::EndpointAuthScheme::with_capacity("sigv4a", 3)
            .put("disableDoubleEncoding", true)
            .put("signingName", "s3".to_string())
            .put("signingRegionSet", vec!["*".to_string().into()]);
        aws_sdk_s3::config::endpoint::EndpointFuture::ready(Ok(aws_sdk_s3::config::endpoint::Endpoint::builder().url(url).auth_scheme(scheme).build()))
    }
}

fn sigv4a_client(t: &TestServer, secret: &str, seen: &SeenAuth) -> aws_sdk_s3::Client {
    let conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_resolver(SigV4aEndpoint(t.endpoint.clone()))
        .credentials_provider(Credentials::new(ACCESS, secret, None, None, "test"))
        .interceptor(seen.clone())
        .build();
    aws_sdk_s3::Client::from_conf(conf)
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv4a_through_the_sdk() {
    let t = start().await;
    bucket(&t, "v4a").await;
    let seen = SeenAuth::default();
    let c = sigv4a_client(&t, SECRET, &seen);
    let data = data(200_000, 5);
    c.put_object().bucket("v4a").key("k").body(ByteStream::from(data.clone())).send().await.unwrap();
    let got = c.get_object().bucket("v4a").key("k").send().await.unwrap();
    assert_eq!(got.body.collect().await.unwrap().into_bytes().as_ref(), &data[..]);
    c.delete_object().bucket("v4a").key("k").send().await.unwrap();
    let schemes = seen.0.lock().unwrap().clone();
    assert!(schemes.len() >= 3 && schemes.iter().all(|s| s == "AWS4-ECDSA-P256-SHA256"), "the SDK signed with SigV4a: {schemes:?}");
    // Multipart, listing and copies too.
    let up = c.create_multipart_upload().bucket("v4a").key("mp").send().await.unwrap();
    let p = c.upload_part().bucket("v4a").key("mp").upload_id(up.upload_id().unwrap()).part_number(1).body(ByteStream::from_static(b"part")).send().await.unwrap();
    let parts = aws_sdk_s3::types::CompletedMultipartUpload::builder().parts(aws_sdk_s3::types::CompletedPart::builder().part_number(1).e_tag(p.e_tag().unwrap()).build()).build();
    c.complete_multipart_upload().bucket("v4a").key("mp").upload_id(up.upload_id().unwrap()).multipart_upload(parts).send().await.unwrap();
    c.copy_object().bucket("v4a").key("mp2").copy_source("v4a/mp").send().await.unwrap();
    let l = c.list_objects_v2().bucket("v4a").send().await.unwrap();
    assert_eq!(l.contents().iter().map(|o| o.key().unwrap()).collect::<Vec<_>>(), ["mp", "mp2"]);
    // The wrong secret is refused.
    let e = sigv4a_client(&t, "not-the-secret", &SeenAuth::default()).get_object().bucket("v4a").key("mp").send().await.unwrap_err();
    assert_eq!(e.raw_response().map(|r| r.status().as_u16()), Some(403));
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv4a_streaming_and_presigned_raw() {
    let t = start().await;
    bucket(&t, "v4a").await;
    let host = format!("127.0.0.1:{}", t.port);
    let amz_date = s3_proto::time::amz_date(now_s());
    let payload = data(150_000, 8);
    let crc = b64(&s3_proto::checksum::Algorithm::Crc32c.checksum(&payload));
    let trailers = vec![("x-amz-checksum-crc32c".to_string(), crc.clone())];
    let len = payload.len().to_string();
    for (key, pad) in [("plain-sigs", false), ("padded-sigs", true)] {
        let path = format!("/v4a/{key}");
        let headers = [
            ("host", host.as_str()),
            ("x-amz-date", amz_date.as_str()),
            ("x-amz-region-set", "us-east-1,eu-west-1"),
            ("x-amz-content-sha256", sigv4::STREAMING_ECDSA_PAYLOAD_TRAILER),
            ("x-amz-decoded-content-length", len.as_str()),
            ("x-amz-trailer", "x-amz-checksum-crc32c"),
            ("content-encoding", "aws-chunked"),
        ];
        let auth = sigv4a::authorization("PUT", &path, "", &headers, ACCESS, SECRET);
        let seed = auth.rsplit("Signature=").next().unwrap().to_string();
        let scope = format!("{}/s3/aws4_request", &amz_date[..8]);
        let body = sigv4a::encode_chunked(&payload, 64 * 1024, &sigv4a::derive_key(ACCESS, SECRET), &seed, &amz_date, &scope, &trailers, pad);
        let mut r = reqwest::Client::new().put(format!("{}{path}", t.endpoint)).header("authorization", &auth);
        for (k, v) in headers.iter().filter(|(k, _)| *k != "host") {
            r = r.header(*k, *v);
        }
        let resp = r.body(body.clone()).send().await.unwrap();
        assert_eq!(resp.status(), 200, "{key}: {}", resp.text().await.unwrap());
        let got = t.client.get_object().bucket("v4a").key(key).checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled).send().await.unwrap();
        assert_eq!(got.checksum_crc32_c(), Some(crc.as_str()));
        assert_eq!(got.body.collect().await.unwrap().into_bytes().as_ref(), &payload[..]);
        // A chunk signed with another key fails, and nothing is stored.
        let forged = sigv4a::encode_chunked(&payload, 64 * 1024, &sigv4a::derive_key(ACCESS, "other"), &seed, &amz_date, &scope, &trailers, pad);
        let mut r = reqwest::Client::new().put(format!("{}/v4a/forged", t.endpoint)).header("authorization", sigv4a::authorization("PUT", "/v4a/forged", "", &headers, ACCESS, SECRET));
        for (k, v) in headers.iter().filter(|(k, _)| *k != "host") {
            r = r.header(*k, *v);
        }
        assert_eq!(status_code(r.body(forged).send().await.unwrap()).await, (403, "SignatureDoesNotMatch".into()));
        assert!(t.client.head_object().bucket("v4a").key("forged").send().await.is_err());
    }
    // A presigned SigV4a URL.
    let q = sigv4a::presign_query("GET", &host, "/v4a/plain-sigs", "*", ACCESS, SECRET, now_s(), 300);
    let r = reqwest::get(format!("{}/v4a/plain-sigs?{q}", t.endpoint)).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().len(), payload.len());
    let r = reqwest::Client::new().put(format!("{}/v4a/plain-sigs?{q}", t.endpoint)).body("x").send().await.unwrap();
    assert_eq!(status_code(r).await, (403, "SignatureDoesNotMatch".into()), "signed for GET");
}

/// A signature covers every `x-amz-*` header of its request, whatever the scheme and wherever it
/// is: a request with one it leaves out is refused, and nothing is written.
#[tokio::test(flavor = "multi_thread")]
async fn amz_headers_a_signature_leaves_out_are_refused() {
    let t = start().await;
    bucket(&t, "signed").await;
    bucket(&t, "other").await;
    t.client.put_object().bucket("other").key("doc.txt").body(ByteStream::from_static(b"theirs")).send().await.unwrap();
    let http = reqwest::Client::new();
    let (path, host, amz_date) = ("/signed/up.txt", format!("127.0.0.1:{}", t.port), s3_proto::time::amz_date(now_s()));
    let url = format!("{}{path}", t.endpoint);
    let mut headers = vec![("host", host.as_str()), ("x-amz-date", amz_date.as_str()), ("x-amz-content-sha256", sigv4::UNSIGNED_PAYLOAD)];
    let v4 = sigv4::authorization("PUT", path, "", &headers, ACCESS, SECRET, REGION);
    headers.push(("x-amz-region-set", "*"));
    let v4a = sigv4a::authorization("PUT", path, "", &headers, ACCESS, SECRET);
    let v4_link = sigv4::presign_url(&sigv4::Presign { method: "PUT", endpoint: &t.endpoint, path, query: &[], access_key: ACCESS, secret: SECRET, region: REGION, now: now_s(), expires_s: 300 });
    let v4a_link = format!("{url}?{}", sigv4a::presign_query("PUT", &host, path, "*", ACCESS, SECRET, now_s(), 300));
    let by_header = |auth: &str| http.put(&url).header("authorization", auth).header("x-amz-date", &amz_date).header("x-amz-content-sha256", sigv4::UNSIGNED_PAYLOAD);
    let ways = [
        ("a SigV4 link", http.put(&v4_link).header("x-amz-content-sha256", sigv4::UNSIGNED_PAYLOAD)),
        ("a SigV4a link", http.put(&v4a_link)),
        ("a SigV4 header", by_header(&v4)),
        ("a SigV4a header", by_header(&v4a).header("x-amz-region-set", "*")),
    ];
    for (way, request) in &ways {
        for (name, value) in [("x-amz-copy-source", "/other/doc.txt"), ("x-amz-meta-note", "added"), ("x-amz-tagging", "a=b")] {
            let r = request.try_clone().unwrap().header(name, value).body("mine").send().await.unwrap();
            let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
            assert_eq!((status, error_code(&body).as_str()), (403, "AccessDenied"), "{way}, {name}: {body}");
            assert!(body.contains(&format!("<HeadersNotSigned>{name}</HeadersNotSigned>")), "{way}: {body}");
        }
        assert!(t.client.head_object().bucket("signed").key("up.txt").send().await.is_err(), "{way}: nothing was written");
        // Other headers needn't be signed: a type, or what a proxy adds.
        let r = request.try_clone().unwrap().header("content-type", "text/plain").header("x-amzn-trace-id", "Root=1").body("mine").send().await.unwrap();
        assert_eq!(r.status(), 200, "{way}: {}", r.text().await.unwrap());
        let got = t.client.get_object().bucket("signed").key("up.txt").send().await.unwrap();
        assert_eq!(got.body.collect().await.unwrap().into_bytes().as_ref(), b"mine", "{way}");
        t.client.delete_object().bucket("signed").key("up.txt").send().await.unwrap();
    }
    // SigV2 signs every `x-amz-*` header a request has, so one that's added breaks the signature.
    let hosts = [("host", host.as_str())];
    let q = sigv2::presign_query(&Request { method: "PUT", path, query: "", headers: &hosts }, ACCESS, SECRET, now_s() + 300, None);
    let r = http.put(format!("{url}?{q}")).header("x-amz-copy-source", "/other/doc.txt").send().await.unwrap();
    assert_eq!(status_code(r).await, (403, "SignatureDoesNotMatch".into()));
    assert!(t.client.head_object().bucket("signed").key("up.txt").send().await.is_err(), "a SigV2 link: nothing was written");
}

/// A policy's `s3:x-amz-content-sha256` is the hash a body is checked against: the header of a
/// request whose signature covers no hash counts for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_reads_only_a_payload_hash_that_is_checked() {
    let t = start().await;
    bucket(&t, "hashed").await;
    let (path, hash) = ("/hashed/doc.txt", sha256_hex(b"agreed"));
    let policy = serde_json::json!({"Version": "2012-10-17", "Statement": [
        {"Effect": "Deny", "Principal": "*", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::hashed/*", "Condition": {"StringNotEquals": {"s3:x-amz-content-sha256": hash}}}
    ]});
    t.client.put_bucket_policy().bucket("hashed").policy(policy.to_string()).send().await.unwrap();
    let put = |body: &[u8]| Raw { body: body.to_vec(), ..Raw::new("PUT", path) };
    assert_eq!(status_code(put(b"another").send(&t).await).await, (403, "AccessDenied".into()));
    let r = put(b"agreed").send(&t).await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());

    let link = sigv4::presign_url(&sigv4::Presign { method: "PUT", endpoint: &t.endpoint, path, query: &[], access_key: ACCESS, secret: SECRET, region: REGION, now: now_s(), expires_s: 300 });
    let r = reqwest::Client::new().put(link).header("x-amz-content-sha256", &hash).body("another").send().await.unwrap();
    assert_eq!(status_code(r).await, (403, "AccessDenied".into()), "a link");
    let mut v2 = V2::new("PUT", path);
    v2.headers.push(("x-amz-content-sha256", hash));
    v2.body = b"another".to_vec();
    assert_eq!(status_code(v2.send(&t, None).await).await, (403, "AccessDenied".into()), "SigV2");
    let got = t.client.get_object().bucket("hashed").key("doc.txt").send().await.unwrap();
    assert_eq!(got.body.collect().await.unwrap().into_bytes().as_ref(), b"agreed");
}

/// How [`upload`] signs.
const WAYS: [&str; 6] = ["a SigV4 header", "a SigV2 header", "a SigV4 link", "a SigV2 link", "a SigV4 form", "a SigV2 form"];

/// Upload `/ways/doc.txt` with a form of `fields` and a policy of `conditions` (its key and bucket added).
async fn form(t: &TestServer, fields: &[(&str, &str)], conditions: &[serde_json::Value], sign: impl Fn(&str) -> (&'static str, String)) -> u16 {
    let conditions: Vec<_> = [serde_json::json!({"bucket": "ways"}), serde_json::json!({"key": "doc.txt"})].iter().chain(conditions).cloned().collect();
    let policy = b64(serde_json::json!({"expiration": "2099-01-01T00:00:00Z", "conditions": conditions}).to_string().as_bytes());
    let (name, signature) = sign(&policy);
    let mut b = String::new();
    for (k, v) in [("key", "doc.txt"), ("policy", policy.as_str()), (name, signature.as_str())].iter().chain(fields) {
        b.push_str(&format!("--xx\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    b.push_str("--xx\r\nContent-Disposition: form-data; name=\"file\"; filename=\"doc.txt\"\r\n\r\nmine\r\n--xx--\r\n");
    reqwest::Client::new().post(format!("{}/ways", t.endpoint)).header("content-type", "multipart/form-data; boundary=xx").body(b).send().await.unwrap().status().as_u16()
}

/// [`form`] signed with SigV4 for the day of `day` (Unix seconds), its `x-amz-date` of `date`. Not
/// `exact`: its policy lets whoever has it send another one.
async fn form_v4(t: &TestServer, day: i64, date: i64, exact: bool) -> u16 {
    let (day, date) = (s3_proto::time::amz_date(day)[..8].to_string(), s3_proto::time::amz_date(date));
    let credential = format!("{ACCESS}/{day}/{REGION}/s3/aws4_request");
    let fields = [("x-amz-algorithm", sigv4::ALGORITHM), ("x-amz-credential", credential.as_str()), ("x-amz-date", date.as_str())];
    let dated = if exact { serde_json::json!({"x-amz-date": date}) } else { serde_json::json!(["starts-with", "$x-amz-date", ""]) };
    let conditions = [serde_json::json!({"x-amz-algorithm": sigv4::ALGORITHM}), serde_json::json!({"x-amz-credential": credential}), dated];
    form(t, &fields, &conditions, |policy| ("x-amz-signature", sigv4::sign(&sigv4::signing_key(SECRET, &day, REGION, "s3"), policy))).await
}

/// Upload `/ways/doc.txt` signed `way`, a SigV4 link and form `age_s` seconds ago: the status.
async fn upload(t: &TestServer, way: &str, age_s: i64) -> u16 {
    let path = "/ways/doc.txt";
    let link = |url: String| async move { reqwest::Client::new().put(url).body("mine").send().await.unwrap().status().as_u16() };
    match way {
        "a SigV4 header" => Raw { body: b"mine".to_vec(), ..Raw::new("PUT", path) }.send(t).await.status().as_u16(),
        "a SigV2 header" => V2 { body: b"mine".to_vec(), ..V2::new("PUT", path) }.send(t, None).await.status().as_u16(),
        "a SigV4 link" => link(sigv4::presign_url(&sigv4::Presign { method: "PUT", endpoint: &t.endpoint, path, query: &[], access_key: ACCESS, secret: SECRET, region: REGION, now: now_s() - age_s, expires_s: 86_400 })).await,
        "a SigV2 link" => {
            let host = format!("127.0.0.1:{}", t.port);
            let q = sigv2::presign_query(&Request { method: "PUT", path, query: "", headers: &[("host", host.as_str())] }, ACCESS, SECRET, now_s() + 300, None);
            link(format!("{}{path}?{q}", t.endpoint)).await
        }
        "a SigV4 form" => form_v4(t, now_s() - age_s, now_s() - age_s, true).await,
        "a SigV2 form" => form(t, &[("AWSAccessKeyId", ACCESS)], &[], |policy| ("signature", sigv2::sign(SECRET, policy))).await,
        way => panic!("{way}"),
    }
}

/// The bucket's policy denies uploads on `condition`.
async fn deny(t: &TestServer, condition: serde_json::Value) {
    let policy = serde_json::json!({"Version": "2012-10-17", "Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::ways/*", "Condition": condition}]});
    t.client.put_bucket_policy().bucket("ways").policy(policy.to_string()).send().await.unwrap();
}

/// The ways of signing (`age_s` seconds ago) that a policy denying uploads on `condition` refuses.
async fn refused(t: &TestServer, condition: serde_json::Value, age_s: i64) -> Vec<&'static str> {
    deny(t, condition).await;
    let mut out = Vec::new();
    for way in WAYS {
        match upload(t, way, age_s).await {
            200 | 204 => {}
            403 => out.push(way),
            s => panic!("{way}: {s}"),
        }
    }
    out
}

/// `s3:authType` says whether a request is signed in its headers, its query or a form.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_reads_where_a_request_is_signed() {
    let t = start().await;
    bucket(&t, "ways").await;
    let (links, forms) = (["a SigV4 link", "a SigV2 link"], ["a SigV4 form", "a SigV2 form"]);
    assert_eq!(refused(&t, serde_json::json!({"StringNotEquals": {"s3:authType": "REST-HEADER"}}), 0).await, [links, forms].concat());
    // As AWS's own example writes it.
    assert_eq!(refused(&t, serde_json::json!({"StringEquals": {"s3:authType": "REST-query-string"}}), 0).await, links);
    assert_eq!(refused(&t, serde_json::json!({"StringEquals": {"s3:authType": "POST"}}), 0).await, forms);
}

/// `s3:signatureversion` is `AWS` for SigV2, however the request is signed.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_reads_which_signature_version_a_request_has() {
    let t = start().await;
    bucket(&t, "ways").await;
    let v2 = ["a SigV2 header", "a SigV2 link", "a SigV2 form"];
    assert_eq!(refused(&t, serde_json::json!({"StringEquals": {"s3:signatureversion": "AWS"}}), 0).await, v2);
    assert_eq!(refused(&t, serde_json::json!({"StringNotEquals": {"s3:signatureversion": "AWS4-HMAC-SHA256"}}), 0).await, v2);
}

/// `s3:signatureAge` is how long ago (in milliseconds) a link or a form was signed; 0 for SigV2.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_reads_how_old_a_signature_is() {
    let t = start().await;
    bucket(&t, "ways").await;
    let ten_minutes = serde_json::json!({"NumericGreaterThan": {"s3:signatureAge": "600000"}});
    assert_eq!(refused(&t, ten_minutes.clone(), 0).await, Vec::<&str>::new());
    assert_eq!(refused(&t, ten_minutes, 1200).await, ["a SigV4 link", "a SigV4 form"]);
    // A form's date counts as far as its signature fixes it: not one of another day than the
    // credential's, one ahead of the clock, or one that whoever has the form may write.
    let (now, day) = (now_s(), 86_400);
    assert_eq!(form_v4(&t, now, now, true).await, 204);
    assert_eq!(form_v4(&t, now - 2 * day, now, true).await, 403);
    assert_eq!(form_v4(&t, now + 2 * day, now + 2 * day, true).await, 403);
    // Ten minutes more than since the end of yesterday, and less than since its start.
    let end_of_yesterday = now - now % day - 1;
    deny(&t, serde_json::json!({"NumericGreaterThan": {"s3:signatureAge": ((now - end_of_yesterday + 600) * 1000).to_string()}})).await;
    assert_eq!(form_v4(&t, end_of_yesterday, end_of_yesterday, true).await, 204);
    assert_eq!(form_v4(&t, end_of_yesterday, end_of_yesterday, false).await, 403);
}

use s3_proto::checksum::{b64, md5};
