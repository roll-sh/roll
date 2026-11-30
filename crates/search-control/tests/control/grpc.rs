//! A gRPC client for the OTLP tests, shared by `control.rs` and `cluster.rs`.

/// One unary gRPC call over cleartext HTTP/2 (prior knowledge, as a Collector's `otlp` exporter
/// with `tls.insecure` makes it): `framed` is the call's bytes as sent, prefix included. The
/// answer's `grpc-status`, `grpc-message`, message (without its prefix) and whether it carried
/// `grpc-status-details-bin`.
pub async fn grpc(addr: &str, method: &str, authorization: Option<&str>, encoding: Option<&str>, framed: Vec<u8>) -> (u32, String, Vec<u8>, bool) {
    use http_body_util::BodyExt;
    let io = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut send, conn) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), hyper_util::rt::TokioIo::new(io)).await.unwrap();
    tokio::spawn(conn);
    let mut req = hyper::Request::post(format!("http://{addr}{method}")).header("content-type", "application/grpc").header("te", "trailers");
    if let Some(a) = authorization {
        req = req.header("authorization", a);
    }
    if let Some(enc) = encoding {
        req = req.header("grpc-encoding", enc);
    }
    let resp = send.send_request(req.body(http_body_util::Full::new(bytes::Bytes::from(framed))).unwrap()).await.unwrap();
    assert_eq!((resp.status().as_u16(), resp.headers().get("content-type").and_then(|h| h.to_str().ok())), (200, Some("application/grpc")));
    let got = resp.into_body().collect().await.unwrap();
    let trailers = got.trailers().cloned().unwrap_or_default();
    let text = |name: &str| trailers.get(name).and_then(|h| h.to_str().ok()).unwrap_or_default().to_string();
    let body = got.to_bytes();
    let message = match body.len() {
        0 => Vec::new(),
        n => {
            assert_eq!((body[0], u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize), (0, n - 5), "one uncompressed message");
            body[5..].to_vec()
        }
    };
    (text("grpc-status").parse().expect("a grpc-status trailer"), text("grpc-message"), message, trailers.contains_key("grpc-status-details-bin"))
}
