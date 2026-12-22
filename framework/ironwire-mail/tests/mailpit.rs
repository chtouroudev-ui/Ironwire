//! With real mail servers, which insist on TLS and a password: scripts/mail.sh.

use ironwire_mail::{Mail, MailConfig, MailError, Mailer, Tls};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const SERVERS: [(Tls, u16, u16); 2] = [(Tls::StartTls, 55437, 55439), (Tls::Implicit, 55438, 55440)];

fn config(tls: Tls, port: u16) -> MailConfig {
    let variable = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    MailConfig {
        port: Some(port),
        tls,
        ca_file: Some(variable("TEST_SMTP_CA").into()),
        login: Some(("ada".to_string(), variable("TEST_SMTP_PASSWORD"))),
        timeout: Duration::from_secs(5),
        ..MailConfig::new("localhost", "Shop <shop@example.org>")
    }
}

/// Asks the API of a server, which speaks HTTP.
async fn api(port: u16, method: &str, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let length = body.len();
    let head = format!("{method} {path} HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\n");
    stream.write_all(format!("{head}Content-Length: {length}\r\n\r\n{body}").as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.split(' ').nth(1) == Some("200"), "{answer}");
    answer.split_once("\r\n\r\n").unwrap().1.to_string()
}

async fn find(port: u16, subject: &str) -> Vec<Value> {
    let all: Value = serde_json::from_str(&api(port, "GET", "/api/v1/messages?limit=500", "").await).unwrap();
    all["messages"].as_array().unwrap().iter().filter(|it| it["Subject"] == subject).cloned().collect()
}

/// One test, since the servers are shared.
#[tokio::test]
#[ignore = "needs mail servers: scripts/test-mail.sh"]
async fn real_servers() {
    for (tls, port, http) in SERVERS {
        // A run that failed can have left it refusing.
        let chaos = async |it: Value| drop(api(http, "PUT", "/api/v1/chaos", &it.to_string()).await);
        chaos(json!({})).await;
        api(http, "DELETE", "/api/v1/messages", "").await;
        let good = config(tls, port);
        let mailer = Mailer::new(&good).unwrap();
        mailer.ping().await.unwrap();

        let subject = "Größe\r\nBcc: evil@example.net";
        let mail = Mail::to(("Ada Löwe, \"x\"", "ada@example.org"))
            .bcc("secret@example.org")
            .subject(subject)
            .text("Grüße\r\n.\r\nafter a dot")
            .html("<b>Grüße</b>")
            .attach("ü\r\n\".pdf", "application/pdf", (0..=255).collect::<Vec<u8>>());
        mailer.send(&mail).await.unwrap();
        let all: Value = serde_json::from_str(&api(http, "GET", "/api/v1/messages", "").await).unwrap();
        assert_eq!(all["total"], 1);
        let id = all["messages"][0]["ID"].as_str().unwrap();
        let got: Value = serde_json::from_str(&api(http, "GET", &format!("/api/v1/message/{id}"), "").await).unwrap();
        assert_eq!(got["From"], json!({"Name": "Shop", "Address": "shop@example.org"}));
        assert_eq!(got["To"][0], json!({"Name": "Ada Löwe, \"x\"", "Address": "ada@example.org"}));
        assert_eq!(got["Subject"], subject);
        assert!(
            got["Text"].as_str().unwrap().contains("after a dot") && got["Text"].as_str().unwrap().contains("Grüße")
        );
        assert_eq!(got["HTML"].as_str().unwrap().trim(), "<b>Grüße</b>");
        assert_eq!((got["Attachments"].as_array().unwrap().len(), &got["Attachments"][0]["Size"]), (1, &json!(256)));
        let to: Vec<_> = got["To"].as_array().unwrap().iter().chain(got["Cc"].as_array().unwrap()).collect();
        assert_eq!(to.len(), 1, "{got}");
        // Those who get it without a header that says so.
        assert_eq!(got["Bcc"], json!([{"Name": "", "Address": "secret@example.org"}]));

        // Many at once, with a few connections.
        let all: Vec<_> = (0..200)
            .map(|_| {
                let mailer = mailer.clone();
                let mail = Mail::to("a@example.org").subject("many").text("a");
                tokio::spawn(async move { mailer.send(&mail).await })
            })
            .collect();
        for one in all {
            one.await.unwrap().unwrap();
        }
        assert_eq!(find(http, "many").await.len(), 200);

        // Who is not who they say, or a certificate of nobody we know.
        let mail = || Mail::to("a@example.org").subject("never").text("a");
        let refused = async |config: MailConfig| Mailer::new(&config).unwrap().send(&mail()).await.unwrap_err();
        let login = Some(("ada".to_string(), "wrong".to_string()));
        assert_eq!(refused(MailConfig { login, ..good.clone() }).await, MailError::Login);
        assert!(matches!(refused(MailConfig { login: None, ..good.clone() }).await, MailError::Refused(530)));
        assert_eq!(refused(MailConfig { ca_file: None, ..good.clone() }).await, MailError::Unreachable);
        let another = Some(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/another-ca.pem").into());
        assert_eq!(refused(MailConfig { ca_file: another, ..good.clone() }).await, MailError::Unreachable);
        // The certificate is for `localhost`.
        assert_eq!(refused(MailConfig { host: "127.0.0.1".to_string(), ..good.clone() }).await, MailError::Unreachable);
        let other = if tls == Tls::Implicit { Tls::StartTls } else { Tls::Implicit };
        assert_eq!(refused(MailConfig { tls: other, ..good.clone() }).await, MailError::Unreachable);

        // It refuses, and then does not.
        chaos(json!({"Recipient": {"ErrorCode": 451, "Probability": 100}})).await;
        assert_eq!(mailer.send(&mail()).await, Err(MailError::Later(451)));
        chaos(json!({"Sender": {"ErrorCode": 550, "Probability": 100}})).await;
        assert_eq!(mailer.send(&mail()).await, Err(MailError::Refused(550)));
        chaos(json!({"Authentication": {"ErrorCode": 535, "Probability": 100}})).await;
        assert_eq!(refused(good.clone()).await, MailError::Login);
        chaos(json!({})).await;
        assert!(find(http, "never").await.is_empty());
        mailer.send(&mail().subject("again")).await.unwrap();
        assert_eq!(find(http, "again").await.len(), 1);
    }
}

/// The network goes away and comes back.
#[tokio::test]
#[ignore = "needs mail servers: scripts/test-mail.sh"]
async fn it_goes_away_and_comes_back() {
    let (tls, port, _) = SERVERS[1];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own = listener.local_addr().unwrap().port();
    let (is_up, state) = watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            if !*state.borrow() {
                continue;
            }
            let mut state = state.clone();
            tokio::spawn(async move {
                let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut client, &mut server) => {}
                    _ = state.wait_for(|it| !it) => {}
                }
            });
        }
    });
    let mailer = Mailer::new(&config(tls, own)).unwrap();
    let mail = || Mail::to("a@example.org").subject("line").text("a");
    mailer.send(&mail()).await.unwrap();
    is_up.send_replace(false);
    for _ in 0..3 {
        assert_eq!(mailer.send(&mail()).await, Err(MailError::Unreachable));
        assert!(mailer.ping().await.is_err());
    }
    is_up.send_replace(true);
    mailer.send(&mail()).await.unwrap();
}
