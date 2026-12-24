//! Calls of all four kinds over real connections, and what the limits do to them.

use h2::client::SendRequest;
use ironwire_client::Caller;
use ironwire_grpc::tonic::{Code, Request, Response, Status, Streaming, async_trait};
use ironwire_grpc::{Channel, ChannelConfig, Deadline, Grpc, to_status};
use ironwire_security::AuthUser;
use ironwire_security::testing::TestIssuer;
use ironwire_web::*;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use talk::Words;
use talk::talk_client::TalkClient;
use talk::talk_server::{Talk, TalkServer};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic_health::pb::HealthCheckRequest;
use tonic_health::pb::health_client::HealthClient;

#[allow(clippy::all, clippy::pedantic)]
mod talk {
    include!("proto/talk.v1.rs");
}

const PATIENCE: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(400);

#[derive(Clone, Default)]
struct Talker {
    /// Handlers at work.
    now: Arc<AtomicUsize>,
    /// Another service, for `Say("ask")`.
    next: Option<Channel>,
}

struct AtWork(Arc<AtomicUsize>);

impl Talker {
    fn at_work(&self) -> AtWork {
        self.now.fetch_add(1, Relaxed);
        AtWork(self.now.clone())
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

fn words(text: impl Into<String>, number: i64) -> Words {
    Words { text: text.into(), number }
}

type Answers = ReceiverStream<Result<Words, Status>>;

#[async_trait]
impl Talk for Talker {
    async fn say(&self, request: Request<Words>) -> Result<Response<Words>, Status> {
        let _here = self.at_work();
        let text = request.get_ref().text.clone();
        Ok(Response::new(match &*text {
            "who" => words(request.extensions().get::<AuthUser>().map_or("nobody", AuthUser::subject), 0),
            "headers" => {
                let of = |name| request.metadata().get(name).map_or("-", |it| it.to_str().unwrap());
                words(format!("{} {}", of("authorization"), of("x-request-id")), 0)
            }
            "time" => {
                let deadline = request.extensions().get::<Deadline>().unwrap();
                assert_eq!(Deadline::current(), Some(*deadline));
                words("", deadline.left().as_millis().try_into().unwrap())
            }
            "ask" => {
                let caller = Caller::from_headers(request.metadata().as_ref());
                let mut next = TalkClient::new(self.next.as_ref().unwrap().on_behalf_of(&caller));
                next.say(words("time", 0)).await?.into_inner()
            }
            "hang" => std::future::pending().await,
            "taken" => return Err(to_status(AppError::conflict("It is taken."))),
            "broken" => return Err(to_status(AppError::internal("the password is hunter2"))),
            "panic" => panic!("on purpose"),
            _ => words(text, request.get_ref().number + 1),
        }))
    }

    type CountStream = Answers;

    async fn count(&self, request: Request<Words>) -> Result<Response<Answers>, Status> {
        let here = self.at_work();
        let (sender, answers) = mpsc::channel(1);
        tokio::spawn(async move {
            let _here = here;
            let Words { text, number } = request.into_inner();
            for number in 0..number {
                if sender.send(Ok(words("", number))).await.is_err() {
                    return;
                }
            }
            if text == "hang" {
                sender.closed().await;
            } else if text == "fail" {
                let _ = sender.send(Err(Status::data_loss("no more"))).await;
            }
        });
        Ok(Response::new(ReceiverStream::new(answers)))
    }

    async fn sum(&self, request: Request<Streaming<Words>>) -> Result<Response<Words>, Status> {
        let _here = self.at_work();
        let mut all = request.into_inner();
        let mut sum = 0;
        while let Some(it) = all.message().await? {
            sum += it.number;
        }
        Ok(Response::new(words("", sum)))
    }

    type EchoStream = Streaming<Words>;

    async fn echo(&self, request: Request<Streaming<Words>>) -> Result<Response<Streaming<Words>>, Status> {
        Ok(Response::new(request.into_inner()))
    }
}

struct Running {
    address: SocketAddr,
    folder: PathBuf,
    certificate: Vec<u8>,
    now: Arc<AtomicUsize>,
    stop: Option<oneshot::Sender<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn quiet() -> Config {
    Config { access_log: false, ..Config::default() }
}

async fn start(talker: Talker, config: Config, change: impl FnOnce(Grpc) -> Router<()>) -> Running {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let name = format!("ironwire-calls-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed));
    let folder = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("cert.pem"), cert.pem()).unwrap();
    std::fs::write(folder.join("key.pem"), signing_key.serialize_pem()).unwrap();
    let now = talker.now.clone();
    let app = change(Grpc::new().service(TalkServer::new(talker))).route("/", get(async || "hello")).with_state(());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let tls = TlsConfig::new(folder.join("cert.pem"), folder.join("key.pem"));
    let server = Server::with_tls(app, config, &tls).unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(server.serve(listener, async move {
        let _ = stopped.await;
    }));
    Running { address, folder, certificate: cert.der().to_vec(), now, stop: Some(stop) }
}

async fn simple() -> Running {
    start(Talker::default(), quiet(), Grpc::into_router).await
}

impl Running {
    fn config(&self) -> ChannelConfig {
        let url = format!("https://localhost:{}", self.address.port());
        ChannelConfig { root_certificates: Some(self.folder.join("cert.pem")), ..ChannelConfig::new(url) }
    }

    fn channel(&self) -> Channel {
        Channel::new(self.config()).unwrap()
    }

    fn client(&self) -> TalkClient<Channel> {
        TalkClient::new(self.channel())
    }

    async fn nobody_works(&self) {
        let wait = async {
            while self.now.load(Relaxed) > 0 {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(PATIENCE, wait).await.expect("a handler is still at work");
    }

    /// Without a client that knows gRPC.
    async fn raw(&self) -> SendRequest<Bytes> {
        use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs::default_provider};
        let mut roots = RootCertStore::empty();
        roots.add(self.certificate.clone().into()).unwrap();
        let config = ClientConfig::builder_with_provider(default_provider().into());
        let config = config.with_safe_default_protocol_versions().unwrap().with_root_certificates(roots);
        let mut config = config.with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let stream = tokio::net::TcpStream::connect(self.address).await.unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config));
        let stream = tls.connect("localhost".try_into().unwrap(), stream).await.unwrap();
        let (client, connection) = h2::client::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        client.ready().await.unwrap()
    }
}

/// The status in the head or in the trailers.
async fn ending(answer: http::Response<h2::RecvStream>) -> (u16, Option<i32>, String) {
    let (head, mut body) = answer.into_parts();
    let mut fields = head.headers;
    while let Some(data) = body.data().await {
        body.flow_control().release_capacity(data.unwrap().len()).unwrap();
    }
    fields.extend(body.trailers().await.unwrap().unwrap_or_default());
    let text = |name| fields.get(name).map(|it: &HeaderValue| it.to_str().unwrap().to_string());
    (head.status.as_u16(), text("grpc-status").map(|it| it.parse().unwrap()), text("grpc-message").unwrap_or_default())
}

fn call(path: &str) -> http::request::Builder {
    http::Request::post(format!("https://localhost{path}")).header("content-type", "application/grpc").header("te", "trailers")
}

fn message(length: u32, body: &[u8]) -> Bytes {
    [&[0], &length.to_be_bytes()[..], body].concat().into()
}

#[tokio::test]
async fn the_four_kinds() {
    let server = simple().await;
    let mut client = server.client();
    assert_eq!(client.say(words("é", 1)).await.unwrap().into_inner(), words("é", 2));

    let answers = client.count(words("", 1000)).await.unwrap().into_inner();
    let numbers: Vec<_> = answers.map(|it| it.unwrap().number).collect().await;
    assert_eq!(numbers, (0..1000).collect::<Vec<_>>());

    let all = tokio_stream::iter((0..1000).map(|it| words("x".repeat(1000), it)));
    assert_eq!(client.sum(all).await.unwrap().into_inner().number, 499_500);

    // An answer for each message before the next is sent.
    let (sender, all) = mpsc::channel(1);
    let mut answers = client.echo(ReceiverStream::new(all)).await.unwrap().into_inner();
    for number in 0..10 {
        sender.send(words("", number)).await.unwrap();
        assert_eq!(timeout(PATIENCE, answers.message()).await.unwrap().unwrap().unwrap().number, number);
    }
    drop(sender);
    assert_eq!(answers.message().await.unwrap(), None);
}

#[tokio::test]
async fn errors() {
    let server = simple().await;
    let mut client = server.client();
    let taken = client.say(words("taken", 0)).await.unwrap_err();
    assert_eq!((taken.code(), taken.message()), (Code::Aborted, "It is taken."));
    let broken = client.say(words("broken", 0)).await.unwrap_err();
    assert_eq!((broken.code(), broken.message()), (Code::Internal, "Internal Server Error"));
    // Our server makes a 500 of it, which has no status.
    assert_eq!(client.say(words("panic", 0)).await.unwrap_err().code(), Code::Unknown);
    let mut answers = client.count(words("fail", 2)).await.unwrap().into_inner();
    assert_eq!(answers.next().await.unwrap().unwrap().number, 0);
    assert_eq!(answers.next().await.unwrap().unwrap().number, 1);
    assert_eq!(answers.next().await.unwrap().unwrap_err().code(), Code::DataLoss);
    // The connection is as good as before.
    client.say(words("", 0)).await.unwrap();

    let mut raw = server.raw().await;
    for (path, status, code) in [("/talk.v1.Talk/Shout", 200, Some(12)), ("/talk.v2.Talk/Say", 404, None)] {
        let (answer, _) = raw.send_request(call(path).body(()).unwrap(), true).unwrap();
        let (seen, end, _) = ending(answer.await.unwrap()).await;
        assert_eq!((seen, end), (status, code), "{path}");
    }
    let html = http::Request::post("https://localhost/talk.v1.Talk/Say").header("content-type", "application/grpcs");
    let (answer, _) = raw.send_request(html.body(()).unwrap(), true).unwrap();
    assert_eq!(answer.await.unwrap().status(), 415);
    let bad = call("/talk.v1.Talk/Say").header("grpc-timeout", "soon").body(()).unwrap();
    let (answer, _) = raw.send_request(bad, true).unwrap();
    assert_eq!(ending(answer.await.unwrap()).await.1, Some(3));
}

#[tokio::test]
async fn it_is_next_to_other_routes_and_needs_http2() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let app = Grpc::new().service(TalkServer::new(Talker::default())).into_router().route("/", get(async || "hello"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(Server::new(app.with_state(()), quiet()).serve(listener, std::future::pending()));
    for (line, status) in [("GET /", 200), ("POST /talk.v1.Talk/Say", 505)] {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let rest = "Content-Type: application/grpc\r\nContent-Length: 0\r\nConnection: close";
        stream.write_all(format!("{line} HTTP/1.1\r\nHost: localhost\r\n{rest}\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{answer}");
    }
}

#[tokio::test]
async fn messages_that_are_too_long_or_too_slow() {
    let server = start(Talker::default(), quiet(), |it| it.max_message(1000).message_timeout(SHORT).into_router()).await;
    let mut client = server.client();
    // 2 bytes for the key and the length of the text, one more for its length.
    assert_eq!(client.say(words("x".repeat(997), 0)).await.unwrap().into_inner().number, 1);
    let long = client.say(words("x".repeat(998), 0)).await.unwrap_err();
    assert_eq!(long.code(), Code::ResourceExhausted, "{long:?}");
    // Each has the limit, and not all of them together.
    let all = tokio_stream::iter((0..100).map(|it| words("x".repeat(900), it)));
    client.sum(all).await.unwrap();

    let mut raw = server.raw().await;
    let mut send = |parts: Vec<Bytes>, is_all: bool| {
        let (answer, mut body) = raw.send_request(call("/talk.v1.Talk/Sum").body(()).unwrap(), false).unwrap();
        for part in parts {
            body.send_data(part, false).unwrap();
        }
        if is_all {
            body.send_data(Bytes::new(), true).unwrap();
        }
        async move {
            let answer = timeout(PATIENCE, answer).await.unwrap().unwrap();
            let end = timeout(PATIENCE, ending(answer)).await.unwrap().1;
            drop(body);
            end
        }
    };
    let begin = Instant::now();
    // The length is enough to refuse it.
    assert_eq!(send(vec![message(u32::MAX, b"")], false).await, Some(8));
    assert!(begin.elapsed() < SHORT);
    // Slowly: a head, a head and a part of the message.
    assert_eq!(send(vec![Bytes::from_static(&[0, 0])], false).await, Some(4));
    assert_eq!(send(vec![message(10, b"123")], false).await, Some(4));
    assert!(begin.elapsed() < 20 * SHORT);
    // It ends in the middle of one.
    assert_eq!(send(vec![message(10, b"123")], true).await, Some(13));
    // Many, where each part ends in the middle of one. All of them together may take longer.
    let (answer, mut body) = raw.send_request(call("/talk.v1.Talk/Sum").body(()).unwrap(), false).unwrap();
    let all = message(2, &[0x10, 1]).repeat(8);
    for part in [&all[..10], &all[10..17], &all[17..24], &all[24..31], &all[31..38], &all[38..45], &all[45..]] {
        body.send_data(Bytes::copy_from_slice(part), false).unwrap();
        sleep(SHORT / 3).await;
    }
    body.send_data(Bytes::new(), true).unwrap();
    assert_eq!(ending(answer.await.unwrap()).await.1, Some(0));
    // In small parts, with a pause between two messages that is longer than one may take.
    let (answer, mut body) = raw.send_request(call("/talk.v1.Talk/Sum").body(()).unwrap(), false).unwrap();
    for _ in 0..2 {
        for byte in message(2, &[0x10, 21]) {
            body.send_data(vec![byte].into(), false).unwrap();
        }
        sleep(2 * SHORT).await;
    }
    body.send_data(Bytes::new(), true).unwrap();
    assert_eq!(ending(answer.await.unwrap()).await.1, Some(0));
}

/// Messages that are not complete count as bodies of requests.
#[tokio::test]
async fn no_room() {
    let config = Config { max_body: 1000, max_bodies: 1500, ..quiet() };
    let server = start(Talker::default(), config, |it| it.max_message(1000).into_router()).await;
    let mut raw = server.raw().await;
    let mut open = Vec::new();
    for _ in 0..2 {
        let (answer, mut body) = raw.send_request(call("/talk.v1.Talk/Sum").body(()).unwrap(), false).unwrap();
        body.send_data(message(900, b"1"), false).unwrap();
        open.push((answer, body));
        sleep(SHORT / 4).await;
    }
    let (second, body) = open.pop().unwrap();
    assert_eq!(ending(timeout(PATIENCE, second).await.unwrap().unwrap()).await.1, Some(14));
    drop(body);
    // There is room again once the first is gone.
    drop(open);
    server.nobody_works().await;
    let mut client = server.client();
    client.say(words("x".repeat(900), 0)).await.unwrap();
}

#[tokio::test]
async fn deadlines() {
    let server = start(Talker::default(), quiet(), |it| it.longest_call(2 * SHORT).into_router()).await;
    // That of the client. Ours is a little later here, so that the server is asked.
    let mut raw = server.raw().await;
    for (path, body) in [
        ("/talk.v1.Talk/Say", &[0x0a, 4, b'h', b'a', b'n', b'g'][..]),
        // This answers first, and hangs then.
        ("/talk.v1.Talk/Count", &[0x0a, 4, b'h', b'a', b'n', b'g', 0x10, 3]),
    ] {
        for (time, least) in [(Some("200m"), SHORT / 2), (Some("1H"), 2 * SHORT), (None, 2 * SHORT)] {
            let begin = Instant::now();
            let mut request = call(path);
            if let Some(time) = time {
                request = request.header("grpc-timeout", time);
            }
            let (answer, mut sent) = raw.send_request(request.body(()).unwrap(), false).unwrap();
            sent.send_data(message(body.len().try_into().unwrap(), body), true).unwrap();
            let answer = timeout(PATIENCE, answer).await.unwrap().unwrap();
            assert_eq!(timeout(PATIENCE, ending(answer)).await.unwrap().1, Some(4), "{path} {time:?}");
            assert!((least..least + 2 * SHORT).contains(&begin.elapsed()), "{path} {time:?} {:?}", begin.elapsed());
            server.nobody_works().await;
        }
    }
    // Our client does not wait for the server.
    let mut client = TalkClient::new(Channel::new(ChannelConfig { timeout: SHORT / 2, ..server.config() }).unwrap());
    assert_eq!(client.say(words("hang", 0)).await.unwrap_err().code(), Code::DeadlineExceeded);
    let answers = client.count(words("hang", 1)).await.unwrap().into_inner();
    let all: Vec<_> = answers.collect().await;
    assert_eq!(all.last().unwrap().as_ref().unwrap_err().code(), Code::DeadlineExceeded);
}

/// A service that calls another one waits no longer than its own client.
#[tokio::test]
async fn deadlines_go_on() {
    let second = simple().await;
    let first = start(Talker { next: Some(second.channel()), ..Talker::default() }, quiet(), Grpc::into_router).await;
    let mut client = first.client();
    let mut request = Request::new(words("ask", 0));
    request.set_timeout(Duration::from_secs(3));
    let left = client.say(request).await.unwrap().into_inner().number;
    assert!((1..=3000).contains(&left), "{left}");
    let left = client.say(words("ask", 0)).await.unwrap().into_inner().number;
    assert!((3000..=10_000).contains(&left), "{left}");
}

#[tokio::test]
async fn a_client_that_takes_it_back() {
    let server = simple().await;
    let mut client = server.client();
    for words in [words("hang", 0), words("hang", 5)] {
        let begun = {
            let now = server.now.clone();
            async move {
                while now.load(Relaxed) == 0 {
                    sleep(Duration::from_millis(5)).await;
                }
            }
        };
        if words.number == 0 {
            tokio::select! {
                it = client.say(words) => panic!("{it:?}"),
                () = begun => {}
            }
        } else {
            let mut answers = client.count(words).await.unwrap().into_inner();
            answers.message().await.unwrap().unwrap();
            assert_eq!(server.now.load(Relaxed), 1);
        }
        server.nobody_works().await;
    }
}

#[tokio::test]
async fn who_calls() {
    let issuer = TestIssuer::start().await;
    let auth = issuer.auth();
    let config = |it: Grpc| it.signed_in(&auth).health(async || Ok::<_, BoxError>(())).into_router();
    let server = start(Talker::default(), quiet(), config).await;
    let nobody = server.client().say(words("who", 0)).await.unwrap_err();
    assert_eq!(nobody.code(), Code::Unauthenticated);
    let as_ada = |token: String| {
        let headers = HeaderMap::from_iter([
            (header::AUTHORIZATION, HeaderValue::from_str(&token).unwrap()),
            (HeaderName::from_static("x-other"), HeaderValue::from_static("1")),
        ]);
        Caller::from_headers(&headers)
    };
    let ada = as_ada(issuer.bearer("ada", &[]));
    let trusting = Channel::new(ChannelConfig { forward_auth: true, ..server.config() }).unwrap();
    let mut client = TalkClient::new(trusting.on_behalf_of(&ada));
    assert_eq!(client.say(words("who", 0)).await.unwrap().into_inner().text, "ada");
    let mut bad = TalkClient::new(trusting.on_behalf_of(&as_ada("Bearer a.b.c".into())));
    assert_eq!(bad.say(words("who", 0)).await.unwrap_err().code(), Code::Unauthenticated);
    // A token only goes where the settings say.
    let mut other = TalkClient::new(server.channel().on_behalf_of(&ada));
    assert_eq!(other.say(words("who", 0)).await.unwrap_err().code(), Code::Unauthenticated);
    // Those who look after the servers have no token.
    let mut health = HealthClient::new(server.channel());
    health.check(HealthCheckRequest::default()).await.unwrap();

    // The middleware of a route does it too.
    let config = |it: Grpc| it.into_router().route_layer(auth.require_role("ADMIN"));
    let server = start(Talker::default(), quiet(), config).await;
    let channel = Channel::new(ChannelConfig { forward_auth: true, ..server.config() }).unwrap();
    for (caller, code) in [
        (Caller::from_headers(&HeaderMap::new()), Some(Code::Unauthenticated)),
        (ada, Some(Code::PermissionDenied)),
        (as_ada(issuer.bearer("eve", &["ADMIN"])), None),
    ] {
        let answer = TalkClient::new(channel.on_behalf_of(&caller)).say(words("", 0)).await;
        assert_eq!(answer.err().map(|it| it.code()), code);
    }
}

#[tokio::test]
async fn health() {
    let is_well = Arc::new(AtomicBool::new(true));
    let check = {
        let is_well = is_well.clone();
        move || {
            let is_well = is_well.load(Relaxed);
            async move { if is_well { Ok(()) } else { Err("the database is gone") } }
        }
    };
    let mut server = start(Talker::default(), quiet(), |it| it.health(check).into_router()).await;
    let mut client = HealthClient::new(server.channel());
    let of = |service: &str| HealthCheckRequest { service: service.into() };
    for name in ["", "talk.v1.Talk"] {
        assert_eq!(client.check(of(name)).await.unwrap().into_inner().status, 1);
    }
    assert_eq!(client.check(of("other")).await.unwrap_err().code(), Code::NotFound);
    let mut unknown = client.watch(of("other")).await.unwrap().into_inner();
    assert_eq!(unknown.message().await.unwrap().unwrap().status, 3);
    let mut watched = client.watch(of("talk.v1.Talk")).await.unwrap().into_inner();
    assert_eq!(watched.message().await.unwrap().unwrap().status, 1);
    is_well.store(false, Relaxed);
    assert_eq!(watched.message().await.unwrap().unwrap().status, 2);
    assert_eq!(client.check(of("")).await.unwrap().into_inner().status, 2);
    is_well.store(true, Relaxed);
    assert_eq!(watched.message().await.unwrap().unwrap().status, 1);
    // A server that stops says so while it still answers.
    server.stop.take().unwrap().send(()).unwrap();
    assert_eq!(timeout(PATIENCE, watched.message()).await.unwrap().unwrap().unwrap().status, 2);
}

#[tokio::test]
async fn nobody_there() {
    let channel = Channel::new(ChannelConfig::new("https://localhost:1")).unwrap();
    let error = TalkClient::new(channel).say(words("", 0)).await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Code::Unavailable, "the service cannot be reached"));
    for url in ["localhost:1", "ftp://localhost", "", "https://"] {
        assert!(Channel::new(ChannelConfig::new(url)).is_err(), "{url}");
    }
    // Another certificate than the one it trusts.
    let (one, other) = (simple().await, simple().await);
    let config = ChannelConfig { root_certificates: Some(other.folder.join("cert.pem")), ..one.config() };
    let error = TalkClient::new(Channel::new(config).unwrap()).say(words("", 0)).await.unwrap_err();
    assert_eq!(error.code(), Code::Unavailable);
    // It connects again.
    let mut client = one.client();
    client.say(words("", 0)).await.unwrap();
}

#[test]
#[should_panic(expected = "there are two services talk.v1.Talk")]
fn twice() {
    let _ = Grpc::new().service(TalkServer::new(Talker::default())).service(TalkServer::new(Talker::default()));
}

/// The same service, asked by a client that is not ours: `scripts/test-grpc.sh`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs GRPCURL, the program"]
async fn with_grpcurl() {
    let program = std::env::var("GRPCURL").expect("GRPCURL is where grpcurl is");
    let issuer = TestIssuer::start().await;
    let auth = issuer.auth();
    let config = |it: Grpc| it.signed_in(&auth).max_message(1000).health(async || Ok::<_, BoxError>(())).into_router();
    let server = start(Talker::default(), quiet(), config).await;
    let bearer = format!("authorization: {}", issuer.bearer("ada", &[]));
    let ask = async |headers: &[&str], method: &str, messages: &str| {
        let mut command = tokio::process::Command::new(&program);
        command.arg("-cacert").arg(server.folder.join("cert.pem"));
        command.args(["-import-path", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/proto"), "-emit-defaults"]);
        command.args(["-proto", if method.starts_with("grpc.") { "health.proto" } else { "talk.proto" }]);
        for it in headers {
            command.args(["-H", it]);
        }
        let address = format!("localhost:{}", server.address.port());
        let run = command.args(["-max-time", "2", "-d", messages, &address, method]).output();
        let out = timeout(PATIENCE, run).await.unwrap().unwrap();
        let text = [out.stdout, out.stderr].concat();
        String::from_utf8(text).unwrap().split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let ada = [&*bearer];
    assert_eq!(ask(&ada, "talk.v1.Talk/Say", r#"{"text":"who"}"#).await, r#"{ "text": "ada", "number": "0" }"#);
    let counted = ask(&ada, "talk.v1.Talk/Count", r#"{"number":2}"#).await;
    assert_eq!(counted, r#"{ "text": "", "number": "0" } { "text": "", "number": "1" }"#);
    let three = r#"{"number":2} {"number":3} {"number":4}"#;
    assert_eq!(ask(&ada, "talk.v1.Talk/Sum", three).await, r#"{ "text": "", "number": "9" }"#);
    let echoed = ask(&ada, "talk.v1.Talk/Echo", three).await;
    assert_eq!(echoed.matches("number").count(), 3, "{echoed}");
    let long = format!(r#"{{"text":"{}"}}"#, "x".repeat(2000));
    for (headers, text, code) in [
        (&ada[..], r#"{"text":"taken"}"#, "Aborted Message: It is taken."),
        (&ada, r#"{"text":"panic"}"#, "Unknown"),
        (&ada, r#"{"text":"hang"}"#, "DeadlineExceeded"),
        (&ada, &long, "ResourceExhausted"),
        (&[], "{}", "Unauthenticated"),
    ] {
        let answer = ask(headers, "talk.v1.Talk/Say", text).await;
        assert!(answer.contains(&format!("Code: {code}")), "{code}: {answer}");
    }
    server.nobody_works().await;
    let health = ask(&[], "grpc.health.v1.Health/Check", r#"{"service":"talk.v1.Talk"}"#).await;
    assert_eq!(health, r#"{ "status": "SERVING" }"#);
}
