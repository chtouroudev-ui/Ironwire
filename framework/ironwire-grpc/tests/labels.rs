//! Which methods the metrics name, whoever asks for what. It has a program of its own, since there is one recorder for all.

use ironwire_grpc::Grpc;
use ironwire_grpc::tonic::{Request, Response, Status, Streaming, async_trait};
use ironwire_security::testing::TestIssuer;
use ironwire_web::*;
use std::collections::BTreeSet;
use std::sync::Mutex;
use talk::Words;
use talk::talk_server::{Talk, TalkServer};
use tokio::net::TcpListener;

#[allow(clippy::all, clippy::pedantic)]
mod talk {
    include!("proto/talk.v1.rs");
}

struct Talker;

#[async_trait]
impl Talk for Talker {
    async fn say(&self, _: Request<Words>) -> Result<Response<Words>, Status> {
        Err(Status::internal("always"))
    }

    async fn sum(&self, _: Request<Streaming<Words>>) -> Result<Response<Words>, Status> {
        Ok(Response::new(Words::default()))
    }

    type CountStream = Streaming<Words>;

    async fn count(&self, _: Request<Words>) -> Result<Response<Self::CountStream>, Status> {
        std::future::pending().await
    }

    type EchoStream = Streaming<Words>;

    async fn echo(&self, request: Request<Streaming<Words>>) -> Result<Response<Self::EchoStream>, Status> {
        Ok(Response::new(request.into_inner()))
    }
}

static SEEN: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

fn seen() -> Vec<(String, String)> {
    std::mem::take(&mut *SEEN.lock().unwrap()).into_iter().collect()
}

#[tokio::test]
async fn made_up_methods_have_no_label() {
    assert!(measure::set_recorder(|metric, labels, _| {
        if metric.name == "rpc.server.call.duration" {
            let of = |name| labels.iter().find(|it| it.0 == name).unwrap().1.to_string();
            SEEN.lock().unwrap().insert((of("rpc.method"), of("rpc.response.status_code")));
        }
    }));
    let issuer = TestIssuer::start().await;
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let folder = std::env::temp_dir().join(format!("ironwire-labels-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (cert, key) = (folder.join("cert.pem"), folder.join("key.pem"));
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let app = Grpc::new().service(TalkServer::new(Talker)).signed_in(&issuer.auth()).into_router().with_state(());
    let server = Server::with_tls(app, Config { access_log: false, ..Config::default() }, &TlsConfig::new(&cert, &key));
    std::fs::remove_dir_all(folder).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(server.unwrap().serve(listener, std::future::pending()));

    let mut client = {
        use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs::default_provider};
        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let config = ClientConfig::builder_with_provider(std::sync::Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap().with_root_certificates(roots);
        let mut config = config.with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
        let stream = tls.connect("localhost".try_into().unwrap(), stream).await.unwrap();
        let (client, connection) = h2::client::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        client
    };
    let ada = issuer.bearer("ada", &[]);
    let mut ask = async |method: &str, token: Option<&str>, time: &str| {
        let request = http::Request::post(format!("https://localhost/talk.v1.Talk/{method}"));
        let request = request.header("content-type", "application/grpc").header("grpc-timeout", time);
        let request = token.into_iter().fold(request, |it, token| it.header("authorization", token));
        client = client.clone().ready().await.unwrap();
        let (answer, mut body) = client.send_request(request.body(()).unwrap(), false).unwrap();
        // It can be over before.
        let _ = body.send_data(Bytes::from_static(&[0; 5]), true);
        let mut body = answer.await.unwrap().into_body();
        while let Some(data) = body.data().await {
            body.flow_control().release_capacity(data.unwrap().len()).unwrap();
        }
        let _ = body.trailers().await;
    };
    // Neither before a method was called for the first time nor after it.
    for known in ["_OTHER", "talk.v1.Talk/Say"] {
        for number in 0..20 {
            ask(&format!("Made{number}"), None, "1S").await;
            ask(&format!("Made{number}"), Some(&ada), "soon").await;
            ask(&format!("Made{number}"), Some(&ada), "1S").await;
        }
        ask("Say", None, "1S").await;
        let of = |method: &str, code: &str| (method.to_string(), code.to_string());
        let mut expected = BTreeSet::from(["INVALID_ARGUMENT", "UNAUTHENTICATED", "UNIMPLEMENTED"].map(|it| of("_OTHER", it)));
        expected.insert(of(known, "UNAUTHENTICATED"));
        assert_eq!(seen(), expected.into_iter().collect::<Vec<_>>());
        // One that always fails, one that never answers, and one that does not look at its messages.
        for (method, time, code) in [("Say", "1S", "INTERNAL"), ("Count", "100m", "DEADLINE_EXCEEDED"), ("Echo", "1S", "OK")] {
            ask(method, Some(&ada), time).await;
            assert_eq!(seen(), [of(&format!("talk.v1.Talk/{method}"), code)]);
        }
    }
}
