//! Over HTTPS (`wss://`), with a client of `tokio-tungstenite`.

use futures_util::{SinkExt, StreamExt};
use ironwire_web::*;
use ironwire_websocket::{WebSocket, WebSocketUpgrade};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const PATIENCE: Duration = Duration::from_secs(20);

async fn talk(mut socket: WebSocket) -> Result<(), BoxError> {
    while let Some(message) = socket.receive().await? {
        socket.send(message).await?;
    }
    Ok(())
}

#[tokio::test]
async fn over_https() {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let folder = std::env::temp_dir().join(format!("ironwire-wss-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("cert"), cert.pem()).unwrap();
    std::fs::write(folder.join("key"), signing_key.serialize_pem()).unwrap();
    let app = Router::new().route("/echo", get(async |it: WebSocketUpgrade| it.start(talk))).with_state(());
    let tls = TlsConfig::new(folder.join("cert"), folder.join("key"));
    let server = Server::with_tls(app, Config::default(), &tls);
    std::fs::remove_dir_all(&folder).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(server.unwrap().serve(listener, async { drop(stopped.await) }));

    let mut roots = RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
    let config = config.with_safe_default_protocol_versions().unwrap();
    let config = TlsConnector::from(Arc::new(config.with_root_certificates(roots).with_no_client_auth()));
    let connect = async |origin: &'static str| {
        let stream = TcpStream::connect(address).await.unwrap();
        let stream = config.connect(ServerName::try_from("localhost").unwrap(), stream).await.unwrap();
        let mut request = "wss://localhost/echo".into_client_request().unwrap();
        request.headers_mut().insert("origin", HeaderValue::from_static(origin));
        client_async(request, stream).await
    };
    let (mut socket, _) = connect("https://localhost").await.unwrap();
    // One larger than a record of TLS, and many small ones.
    for length in std::iter::once(60_000).chain(0..200) {
        let text = "é".repeat(length / 2);
        socket.send(Frame::text(text.clone())).await.unwrap();
        let answer = timeout(PATIENCE, socket.next()).await.unwrap().unwrap().unwrap();
        assert_eq!(answer.to_text().unwrap(), text);
    }
    // A page of another site gets no connection.
    assert!(connect("https://evil.example").await.is_err());
    // Nor does one of the same host without encryption: the server knows that it has HTTPS.
    assert!(connect("http://localhost").await.is_err());

    // A stop tells the client, and does not wait for more.
    stop.send(()).unwrap();
    let last = timeout(PATIENCE, socket.next()).await.unwrap().unwrap().unwrap();
    assert!(matches!(last, Frame::Close(Some(it)) if it.code == CloseCode::Away), "it says why");
    drop(socket);
    timeout(PATIENCE, server).await.unwrap().unwrap();
}
