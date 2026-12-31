//! What git hosts deliver, over real connections: what is answered before a body is sent, and that short deliveries are taken in
//! while long ones arrive. (All come from one address, as roll code sees it here.)

mod common;

use common::{App, app};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SECRET: &str = "webhook-secret";
const HOOK: &str = "/v1/code/github/webhook";
const LONG: usize = 25 << 20;

fn hub() -> App {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    let a = app(None);
    let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let mut config = code_github::AppConfig::new(1, key, SECRET, "roll-test");
    config.api_base = "http://127.0.0.1:9/api".into();
    config.web_base = "http://127.0.0.1:9/git".into();
    code_control::github::enable(&a.code, config, Default::default()).unwrap();
    a
}

/// A request's head, whose body of `length` is still to come.
async fn head(base: &str, path: &str, headers: &str, length: usize) -> TcpStream {
    let mut c = TcpStream::connect(base.trim_start_matches("http://")).await.unwrap();
    c.write_all(format!("POST {path} HTTP/1.1\r\nhost: roll\r\ncontent-length: {length}\r\n{headers}\r\n").as_bytes()).await.unwrap();
    c
}

async fn status(c: &mut TcpStream) -> u16 {
    let mut b = [0; 64];
    let n = c.read(&mut b).await.unwrap_or(0);
    String::from_utf8_lossy(&b[..n]).split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivery_is_answered_by_its_headers_where_they_say_enough() {
    let a = hub();
    let base = a.serve().await;
    let signed = format!("x-hub-signature-256: {}\r\n", code_github::webhook::sign(SECRET.as_bytes(), b"{}"));
    let signed = signed.as_str();
    for (path, headers, length, answer) in [
        (HOOK, "", LONG, 401),
        (HOOK, "x-hub-signature-256: sha256=abc\r\n", LONG, 401),
        ("/v1/code/hosts/hooks/repo_none", "x-gitlab-token: x\r\n", LONG, 401),
        (HOOK, signed, LONG + 1, 413),
        // It has fifteen seconds to arrive.
        (HOOK, signed, 2, 503),
    ] {
        let mut c = head(&base, path, headers, length).await;
        assert_eq!(tokio::time::timeout(Duration::from_secs(60), status(&mut c)).await.expect("it doesn't wait for the body"), answer, "{path} {headers} {length}");
    }
}

/// 100 deliveries of 100 KB within five seconds, while twenty of 25 MB arrive, one after the other from each sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_deliveries_are_taken_in_while_long_ones_arrive() {
    let a = hub();
    let base = a.serve().await;
    let over = Arc::new(AtomicBool::new(false));
    let long: Vec<_> = (0..20)
        .map(|_| {
            let (base, over) = (base.clone(), over.clone());
            tokio::spawn(async move {
                let headers = format!("x-hub-signature-256: sha256={}\r\n", "ab".repeat(32));
                while !over.load(Relaxed) {
                    let mut c = head(&base, HOOK, &headers, LONG).await;
                    for _ in 0..LONG >> 16 {
                        let sent = tokio::time::timeout(Duration::from_secs(1), c.write_all(&[b' '; 1 << 16])).await;
                        if over.load(Relaxed) || matches!(sent, Ok(Err(_))) {
                            break;
                        }
                    }
                }
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let body = format!(r#"{{"zen":"{}","hook_id":1}}"#, "x".repeat(100_000));
    let sign = code_github::webhook::sign(SECRET.as_bytes(), body.as_bytes());
    let short: Vec<_> = (0..100)
        .map(|i| {
            let (base, body) = (base.clone(), body.clone());
            let headers = format!("x-hub-signature-256: {sign}\r\nx-github-event: ping\r\nx-github-delivery: d-{i}\r\n");
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50 * i)).await;
                let mut c = head(&base, HOOK, &headers, body.len()).await;
                c.write_all(body.as_bytes()).await.unwrap();
                status(&mut c).await
            })
        })
        .collect();
    for s in short {
        assert_eq!(s.await.unwrap(), 200);
    }
    over.store(true, Relaxed);
    for l in long {
        l.await.unwrap();
    }
}
