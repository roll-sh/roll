//! An answer is flushed when its last byte is written.

#[path = "../../../tests/support/held.rs"]
mod held;

use held::Held;
use lapin::options::*;
use lapin::types::FieldTable;
use lapin::{BasicProperties, Connection, ConnectionProperties};
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};

/// A message of `size` goes in and comes out again, with no heartbeat in between.
async fn there_and_back(addr: std::net::SocketAddr, size: usize) {
    let all = async {
        let conn = Connection::connect(&format!("amqp://guest:guest@{addr}/%2f?heartbeat=0"), ConnectionProperties::default()).await.unwrap();
        let ch = conn.create_channel().await.unwrap();
        ch.queue_declare("q".into(), QueueDeclareOptions::default(), FieldTable::default()).await.unwrap();
        for n in 0..3u8 {
            ch.basic_publish("".into(), "q".into(), BasicPublishOptions::default(), &vec![n; size], BasicProperties::default()).await.unwrap();
            let got = loop {
                if let Some(d) = ch.basic_get("q".into(), BasicGetOptions { no_ack: true }).await.unwrap() {
                    break d;
                }
            };
            assert!(got.data.len() == size && got.data.iter().all(|b| *b == n));
        }
    };
    tokio::time::timeout(Duration::from_secs(20), all).await.expect("an answer isn't flushed");
}

async fn broker() -> Arc<Broker> {
    Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap()
}

#[tokio::test]
async fn an_answer_is_flushed() {
    let (broker, listener) = (broker().await, TcpListener::bind("127.0.0.1:0").await.unwrap());
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((sock, peer)) = listener.accept().await {
            tokio::spawn(mq_amqp::serve_connection(broker.clone(), Held::new(sock), peer, addr, true, None));
        }
    });
    there_and_back(addr, 100).await;
}

/// The same over TLS, with a socket that is full while an answer is written.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_flushed_over_tls() {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let provider = || Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let server = ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(made.cert.der().clone()).unwrap();
    let client = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let (acceptor, connector) = (tokio_rustls::TlsAcceptor::from(Arc::new(server)), tokio_rustls::TlsConnector::from(Arc::new(client)));

    let (broker, listener) = (broker().await, TcpListener::bind("127.0.0.1:0").await.unwrap());
    let over_tls = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((sock, peer)) = listener.accept().await {
            socket2::SockRef::from(&sock).set_send_buffer_size(16 << 10).unwrap();
            let tls = acceptor.accept(sock).await.unwrap();
            tokio::spawn(mq_amqp::serve_connection(broker.clone(), tls, peer, over_tls, true, None));
        }
    });
    // The client's end of TLS, with small buffers.
    let near = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = near.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((plain, _)) = near.accept().await {
            let socket = TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(16 << 10).unwrap();
            let tls = connector.connect(ServerName::try_from("localhost").unwrap(), socket.connect(over_tls).await.unwrap()).await.unwrap();
            let ((mut from, mut to), (mut asks, mut hears)) = (tokio::io::split(tls), plain.into_split());
            tokio::spawn(async move { tokio::io::copy(&mut asks, &mut to).await });
            tokio::spawn(async move {
                let mut some = vec![0; 64 << 10];
                while let Ok(n @ 1..) = from.read(&mut some).await {
                    hears.write_all(&some[..n]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            });
        }
    });
    there_and_back(addr, 1 << 20).await;
}
