//! Load for the sample application, with every answer checked, and at the end
//! what the database holds.
//!
//! Usage: load_crud SERVER CLIENTS ROUNDS   (SERVER is the program `crud`)
//!
//! It starts the server on port 18086, with a new database on the server of
//! TEST_DATABASE_URL, and stops it at the end.
//!
//! In each round a client creates an item, reads it, changes it, moves its
//! stock, asks for more than there is, sends what is not valid, lists, and
//! deletes every second item. All clients also sell from one shared item, with
//! more buyers than stock. It exits with status 1 if anything was wrong.

use ironwire_data::testing::TestDatabase;
use ironwire_test::TestResponse;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;

struct Client {
    address: String,
    stream: TcpStream,
    /// How many requests this connection carried. The server ends it at 1,000.
    used: usize,
    sent: usize,
}

impl Client {
    async fn new(address: &str) -> Client {
        let stream = connect(address).await;
        Client { address: address.to_string(), stream, used: 0, sent: 0 }
    }

    async fn send(&mut self, method: &str, target: &str, body: Option<&Value>) -> (u16, Value) {
        if self.used == 1000 {
            self.stream = connect(&self.address).await;
            self.used = 0;
        }
        self.used += 1;
        self.sent += 1;
        let mut request = format!("{method} {target} HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(body) = body {
            let body = body.to_string();
            request += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        } else {
            request += "\r\n";
        }
        self.stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        while !whole(&bytes) {
            assert!(self.stream.read_buf(&mut bytes).await.unwrap() > 0, "{method} {target}: no answer");
        }
        let (response, length) = TestResponse::parse(&bytes, false);
        assert_eq!(length, bytes.len(), "{method} {target}: more than an answer");
        let body = if response.body().is_empty() { Value::Null } else { response.json() };
        (response.status().as_u16(), body)
    }
}

async fn connect(address: &str) -> TcpStream {
    let stream = TcpStream::connect(address).await.unwrap();
    stream.set_nodelay(true).unwrap();
    stream
}

/// Whether `bytes` are a whole response. Those without a length have no body.
fn whole(bytes: &[u8]) -> bool {
    let Some(end) = bytes.windows(4).position(|it| it == b"\r\n\r\n") else { return false };
    let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
    let length = head.lines().find_map(|it| it.strip_prefix("content-length: ")?.parse::<usize>().ok());
    bytes.len() >= end + 4 + length.unwrap_or(0)
}

/// One client. Returns how many requests it sent, and how many it sold.
async fn client(address: String, n: usize, rounds: usize, shared: i64) -> (usize, i64) {
    let mut http = Client::new(&address).await;
    let mut sold = 0;
    for round in 0..rounds {
        let sku = format!("L-{n}-{round}");
        let mut item = json!({"sku": sku, "name": format!("Item {n}"), "description": "'; --", "price_cents": round});
        let (status, created) = http.send("POST", "/items", Some(&item)).await;
        let id = created["id"].as_i64().unwrap();
        let path = format!("/items/{id}");
        let mut wanted = item.clone();
        wanted["id"] = json!(id);
        wanted["quantity"] = json!(0);
        assert_eq!((status, &created), (201, &wanted));
        assert_eq!(http.send("GET", &path, None).await, (200, wanted.clone()));
        assert_eq!(http.send("POST", "/items", Some(&item)).await.0, 409);

        item["name"] = json!("Neu \u{1f4ba}");
        wanted["name"] = item["name"].clone();
        assert_eq!(http.send("PUT", &path, Some(&item)).await, (200, wanted.clone()));

        let movements = format!("{path}/movements");
        for (change, status, quantity) in [(5, 201, 5), (-3, 201, 2), (-3, 409, 2), (-2, 201, 0)] {
            let body = json!({"change": change, "reason": "load"});
            let (got, moved) = http.send("POST", &movements, Some(&body)).await;
            assert_eq!(got, status);
            if got == 201 {
                assert_eq!(moved["quantity"], quantity);
            }
        }
        let (status, list) = http.send("GET", &movements, None).await;
        let changes: Vec<_> = list.as_array().unwrap().iter().map(|it| it["change"].as_i64().unwrap()).collect();
        assert_eq!((status, changes), (200, vec![-2, -3, 5]));

        let (status, problem) = http.send("POST", "/items", Some(&json!({"sku": "", "name": "", "price_cents": -1}))).await;
        assert_eq!((status, problem["errors"].as_array().unwrap().len()), (422, 3));
        assert_eq!(http.send("GET", "/items/x", None).await.0, 400);
        let (status, page) = http.send("GET", &format!("/items?after={}&limit=5", id - 1), None).await;
        assert_eq!((status, &page[0]), (200, &wanted));

        let one = json!({"change": -1, "reason": "sold"});
        match http.send("POST", &format!("/items/{shared}/movements"), Some(&one)).await.0 {
            201 => sold += 1,
            409 => {}
            other => panic!("a sale got {other}"),
        }
        if round % 2 == 0 {
            assert_eq!(http.send("DELETE", &path, None).await, (204, Value::Null));
            assert_eq!(http.send("GET", &path, None).await.0, 404);
            assert_eq!(http.send("DELETE", &path, None).await.0, 404);
        }
    }
    (http.sent, sold)
}

#[tokio::main]
async fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [server, clients, rounds] = &words[..] else { panic!("load_crud SERVER CLIENTS ROUNDS") };
    let (clients, rounds): (usize, usize) = (clients.parse().unwrap(), rounds.parse().unwrap());
    let test = TestDatabase::create().await;
    let address = "127.0.0.1:18086";
    let mut server = Command::new(server)
        .env("PORT", "18086")
        .env("DATABASE_URL", &test.config.url)
        .env("ACCESS_LOG", "false")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if TcpStream::connect(address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut http = Client::new(address).await;
    let item = json!({"sku": "shared", "name": "Shared", "price_cents": 1});
    let shared = http.send("POST", "/items", Some(&item)).await.1["id"].as_i64().unwrap();
    // Half of what they will ask for.
    let stock = (clients * rounds / 2) as i64;
    let path = format!("/items/{shared}");
    http.send("POST", &format!("{path}/movements"), Some(&json!({"change": stock, "reason": "stock"}))).await;

    let start = Instant::now();
    let tasks: Vec<_> = (0..clients).map(|n| tokio::spawn(client(address.to_string(), n, rounds, shared))).collect();
    let (mut sent, mut sold, mut broken) = (0, 0, 0);
    for task in tasks {
        match task.await {
            Ok((requests, sales)) => (sent, sold) = (sent + requests, sold + sales),
            Err(_) => broken += 1,
        }
    }
    let seconds = start.elapsed().as_secs_f64();
    let rate = sent as f64 / seconds;
    println!("{clients} clients: {sent} answers right, {broken} clients with a wrong one, {seconds:.1} s, {rate:.0} per second");

    // The server closed the first connection, which was idle.
    let mut http = Client::new(address).await;
    // Every item left is as it should be, and none was sold twice.
    let (mut after, mut left) = (0, 0);
    loop {
        let (_, page) = http.send("GET", &format!("/items?after={after}&limit=100"), None).await;
        let Some(last) = page.as_array().unwrap().last() else { break };
        after = last["id"].as_i64().unwrap();
        left += page.as_array().unwrap().iter().filter(|it| it["quantity"] == 0).count();
    }
    let quantity = http.send("GET", &path, None).await.1["quantity"].as_i64().unwrap();
    println!("sold {sold} of {stock}, {quantity} left; {left} items without stock");
    let process = server.id().unwrap();
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    let memory: Vec<_> = status.lines().filter(|it| it.starts_with("VmHWM") || it.starts_with("VmRSS")).collect();
    println!("server: {}", memory.join(", ").replace('\t', " "));
    Command::new("kill").arg(process.to_string()).status().await.unwrap();
    let stopped = server.wait().await.unwrap().success();
    let right = broken == 0 && sold == stock && quantity == 0 && left == clients * (rounds / 2) + 1 && stopped;
    println!("{}", if right { "all is right" } else { "WRONG" });
    if !right {
        std::process::exit(1);
    }
    test.remove().await;
}
