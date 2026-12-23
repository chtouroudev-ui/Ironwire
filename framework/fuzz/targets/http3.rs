#![no_main]
//! Streams of HTTP/3 from a client that does not keep to it, over QUIC on 127.0.0.1. The server goes
//! on answering others, also when a client leaves at any moment.

use ironwire_fuzz::{config, with_tls};
use ironwire_web::{Config, TlsConfig};
use libfuzzer_sys::fuzz_target;
use quinn::crypto::rustls::QuicClientConfig;
use rustls::RootCertStore;
use rustls::crypto::aws_lc_rs::default_provider;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::time::timeout;

struct There {
    runtime: Runtime,
    client: quinn::Endpoint,
    address: SocketAddr,
}

static THERE: LazyLock<There> = LazyLock::new(|| {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let folder = std::env::temp_dir().join(format!("ironwire-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("cert"), made.cert.pem()).unwrap();
    std::fs::write(folder.join("key"), made.signing_key.serialize_pem()).unwrap();
    let mut tls = TlsConfig::new(folder.join("cert"), folder.join("key"));
    (tls.http3, tls.handshake_timeout) = (true, Duration::from_secs(5));
    let (client, address) = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = Config { max_connections_per_address: 0, read_timeout: Duration::from_millis(200), ..config() };
        let server = with_tls(&tls, config);
        tokio::spawn(server.serve(listener, std::future::pending()));
        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.alpn_protocols = vec![b"h3".to_vec()];
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(config).unwrap())));
        (client, address)
    });
    let _ = std::fs::remove_dir_all(folder);
    There { runtime, client, address }
});

const CONTROL: &[u8] = &[0, 4, 0];
/// `GET /` with its host.
const GOOD: &[u8] = b"\x01\x10\0\0\xd1\xd7\xc1\x50\x09localhost";

async fn connect() -> quinn::Connection {
    let connecting = THERE.client.connect(THERE.address, "localhost").unwrap();
    timeout(Duration::from_secs(20), connecting).await.expect("the server is there").unwrap()
}

/// Each stream: a byte for how it is opened and ended, two for how long it is, and what is on it.
fn streams(mut bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut all = Vec::new();
    while let [how, low, high, rest @ ..] = bytes {
        let long = usize::from(u16::from_le_bytes([*low, *high])).min(rest.len());
        all.push((*how, &rest[..long]));
        bytes = &rest[long..];
    }
    all
}

fuzz_target!(|bytes: &[u8]| {
    let [moment, bytes @ ..] = bytes else { return };
    let streams = streams(bytes);
    // After how many steps the client leaves. Most do not before the end.
    let mut left = if *moment < 64 { usize::from(moment / 2) } else { usize::MAX };
    let there = &*THERE;
    there.runtime.block_on(async {
        let conn = connect().await;
        let mut is_over = |conn: &quinn::Connection| {
            left = left.saturating_sub(1);
            if left == 0 {
                conn.close(256_u32.into(), b"");
            }
            left == 0
        };
        // Once at once, and once after the server has had a moment.
        if *moment % 2 == 1 {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
        if is_over(&conn) {
            return;
        }
        if streams.first().is_none_or(|it| it.0 & 8 == 0) {
            let mut control = conn.open_uni().await.unwrap();
            let _ = control.write_all(CONTROL).await;
            tokio::spawn(async move { control.stopped().await });
        }
        let mut answers = Vec::new();
        for (how, bytes) in streams.iter().take(16) {
            let mut out = if how & 1 == 0 {
                let Ok((out, answer)) = conn.open_bi().await else { break };
                answers.push(answer);
                out
            } else {
                let Ok(out) = conn.open_uni().await else { break };
                out
            };
            if is_over(&conn) {
                return;
            }
            let _ = timeout(Duration::from_millis(300), out.write_all(bytes)).await;
            if is_over(&conn) {
                return;
            }
            if how & 2 == 0 {
                let _ = out.finish();
            } else {
                let _ = out.reset(quinn::VarInt::from_u32(u32::from(how >> 4)));
            }
        }
        for mut answer in answers {
            let _ = timeout(Duration::from_millis(100), answer.read_to_end(1 << 20)).await;
            if is_over(&conn) {
                return;
            }
        }
        conn.close(0_u32.into(), b"");

        // Not each time, since it costs as much as the rest.
        if streams.iter().map(|it| it.1.len()).sum::<usize>() % 32 == 0 {
            let conn = connect().await;
            let mut control = conn.open_uni().await.unwrap();
            control.write_all(CONTROL).await.unwrap();
            let (mut out, mut answer) = conn.open_bi().await.unwrap();
            out.write_all(GOOD).await.unwrap();
            out.finish().unwrap();
            let answer = timeout(Duration::from_secs(20), answer.read_to_end(1 << 20)).await.expect("an answer").unwrap();
            assert!(answer.ends_with(b"hello"), "{answer:?}");
            conn.close(0_u32.into(), b"");
        }
    });
});
