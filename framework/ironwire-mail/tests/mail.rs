//! What a mail looks like, and what becomes of it with a server that misbehaves.

use ironwire_mail::testing::TestMailbox;
use ironwire_mail::{Mail, MailConfig, MailError, Mailer, Tls};
use ironwire_web::AppError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::sleep;

fn mail() -> Mail {
    Mail::to("ada@example.org").subject("Hello").text("One.")
}

#[tokio::test]
async fn what_is_sent() {
    let mailbox = TestMailbox::start().await;
    let mailer = Mailer::new(&mailbox.config()).unwrap();
    let mail = Mail::to(("Ada Löwe", "ada@example.org"))
        .and_to("two@example.org")
        .cc("three@example.org")
        .bcc("secret@example.org")
        .reply_to("help@example.org")
        .subject("Größe")
        .text("Grüße\r\n.\r\n.. bye")
        .html("<p>Grüße</p>")
        .attach("prüfung.txt", "text/plain", "a file");
    mailer.send(&mail).await.unwrap();
    mailer.send(&mail).await.unwrap();
    let all = mailbox.received();
    let first = &all[0];
    assert_eq!(first.from, "test@example.org");
    assert_eq!(first.to, ["ada@example.org", "two@example.org", "three@example.org", "secret@example.org"]);
    assert!(!first.message.contains("secret"), "{}", first.message);
    assert_eq!(first.header("From"), "Test <test@example.org>");
    assert_eq!(first.header("Reply-To"), "help@example.org");
    assert_eq!(first.header("Cc"), "three@example.org");
    assert!(first.header("Subject").starts_with("=?utf-8?b?"));
    assert!(first.message.is_ascii() && !first.header("Date").is_empty());
    for part in ["multipart/mixed", "multipart/alternative", "text/plain", "text/html", "attachment"] {
        assert!(first.message.contains(part), "{part}");
    }
    // The same mail twice can be known, and another one is another.
    assert!(first.header("Message-ID").ends_with("@example.org>"));
    assert_eq!(first.header("Message-ID"), all[1].header("Message-ID"));
    mailer.send(&self::mail()).await.unwrap();
    assert_ne!(first.header("Message-ID"), mailbox.received()[2].header("Message-ID"));
    assert!(!format!("{mail:?}").contains("ada"));
}

/// What comes from a client stays where it was put.
#[tokio::test]
async fn text_makes_no_header_and_no_recipient() {
    let mailbox = TestMailbox::start().await;
    let mailer = Mailer::new(&mailbox.config()).unwrap();
    let evil = "a\r\nBcc: evil@example.net\r\n\r\nNew text\nBcc: evil@example.net\r\n.\r\nMAIL FROM:<evil@example.net>";
    let mail = Mail::to((evil, "ada@example.org")).subject(evil).text(evil).attach(evil, "text/plain", evil);
    mailer.send(&mail).await.unwrap();
    let all = mailbox.received();
    assert_eq!((all.len(), all[0].to.as_slice()), (1, &["ada@example.org".to_string()][..]));
    let head = all[0].message.split("\r\n\r\n").next().unwrap();
    for line in head.split("\r\n") {
        assert!(!line.to_ascii_lowercase().starts_with("bcc"), "{head}");
    }
    let names = ["from", "message-id", "subject", "to", "date", "mime-version", "content-type"];
    for line in head.split("\r\n").filter(|it| !it.starts_with([' ', '\t'])) {
        let name = line.split(':').next().unwrap().to_ascii_lowercase();
        assert!(names.contains(&name.as_str()), "{line}");
    }
    // Nor in the headers of a part, where the text cannot hide it.
    mailer.send(&Mail::to("ada@example.org").text("a").attach(evil, "text/plain", "a")).await.unwrap();
    let message = &mailbox.received()[1].message;
    assert!(message.contains("attachment") && !message.contains("evil@example.net"), "{message}");

    let addresses = [
        "",
        "ada",
        "ada@example.org, evil@example.net",
        "ada@example.org>\r\nRCPT TO:<evil@example.net",
        "Ada <ada@example.org>",
        "ada@example.org\r\nBcc: evil@example.net",
        " ada@example.org",
        "a b@example.org",
    ];
    for address in addresses {
        let to = |mail: Mail| {
            [mail.clone().and_to(address), mail.clone().cc(address), mail.clone().bcc(address), mail.reply_to(address)]
        };
        for mail in [Mail::to(address).text("a")].into_iter().chain(to(self::mail())) {
            assert_eq!(mailer.send(&mail).await, Err(MailError::Address), "{address:?}");
        }
    }
    assert_eq!(AppError::from(MailError::Address).status(), 400);
    for mail in [Mail::to("a@example.org"), self::mail().attach("a", "text\r\nBcc: evil@example.net", "")] {
        assert!(matches!(mailer.send(&mail).await, Err(MailError::Mail(_))));
    }
    assert_eq!(mailbox.received().len(), 2);
}

/// A server that answers each command with what the test wants.
struct Fake {
    config: MailConfig,
    /// The answer to a command, such as `RCPT`. `silent` and `cut` are what they say.
    answers: Arc<Mutex<HashMap<&'static str, &'static str>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    async fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = Some(listener.local_addr().unwrap().port());
        let answers = Arc::<Mutex<HashMap<_, _>>>::default();
        let seen = Arc::<Mutex<Vec<String>>>::default();
        let (all, log) = (answers.clone(), seen.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (answers, seen) = (all.clone(), log.clone());
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    let mut command = "HELLO".to_string();
                    let mut in_text = false;
                    loop {
                        seen.lock().unwrap().push(command.clone());
                        let usual = match command.as_str() {
                            "HELLO" => "220 fake",
                            "EHLO" => "250-fake\r\n250 AUTH PLAIN",
                            "DATA" => "354 go on",
                            "AUTH" => "235 ok",
                            _ => "250 ok",
                        };
                        let answer = answers.lock().unwrap().get(command.as_str()).copied().unwrap_or(usual);
                        match answer {
                            "cut" => return,
                            "silent" => {}
                            answer => {
                                let _ = writer.write_all(format!("{answer}\r\n").as_bytes()).await;
                                in_text = answer.starts_with("354");
                            }
                        }
                        loop {
                            let Ok(Some(line)) = lines.next_line().await else {
                                seen.lock().unwrap().push("gone".to_string());
                                return;
                            };
                            if !in_text {
                                command = line.get(..4).unwrap_or("?").to_string();
                                break;
                            }
                            if line == "." {
                                (command, in_text) = ("END".to_string(), false);
                                break;
                            }
                        }
                    }
                });
            }
        });
        let config = MailConfig::new("127.0.0.1", "test@example.org");
        let config = MailConfig { port, tls: Tls::None, timeout: Duration::from_millis(500), ..config };
        Fake { config, answers, seen }
    }

    fn answer(&self, command: &'static str, answer: &'static str) {
        self.answers.lock().unwrap().insert(command, answer);
    }

    fn count(&self, command: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|it| *it == command).count()
    }
}

#[tokio::test]
async fn servers_that_misbehave() {
    let login = Some(("hunter1".to_string(), "hunter2".to_string()));
    let cases = [
        ("HELLO", "421 full", MailError::Later(421)),
        ("HELLO", "silent", MailError::Unreachable),
        ("HELLO", "cut", MailError::Unreachable),
        ("HELLO", "HTTP/1.1 400 Bad Request", MailError::Unreachable),
        ("EHLO", "cut", MailError::Unreachable),
        ("AUTH", "535 no hunter1 hunter2", MailError::Login),
        ("AUTH", "454 later", MailError::Later(454)),
        ("MAIL", "550 no test@example.org", MailError::Refused(550)),
        ("RCPT", "550 no ada@example.org", MailError::Refused(550)),
        ("RCPT", "450 later", MailError::Later(450)),
        ("DATA", "554 no", MailError::Refused(554)),
        ("DATA", "250 out of step", MailError::Unsure),
        ("END", "552 too long", MailError::Refused(552)),
        ("END", "451 later", MailError::Later(451)),
        ("END", "silent", MailError::Unsure),
        ("END", "cut", MailError::Unsure),
    ];
    for (command, answer, expected) in cases {
        let fake = Fake::start().await;
        let mailer = Mailer::new(&MailConfig { login: login.clone(), ..fake.config.clone() }).unwrap();
        fake.answer(command, answer);
        let begin = Instant::now();
        let error = mailer.send(&mail()).await.unwrap_err();
        assert_eq!(error, expected, "{command} {answer}");
        assert!(begin.elapsed() < Duration::from_millis(800), "{command} {answer} {:?}", begin.elapsed());
        let text = error.to_string();
        assert!(!text.contains("hunter") && !text.contains("example"), "{text}");
        let is_later = matches!(expected, MailError::Later(_) | MailError::Unreachable);
        assert_eq!(AppError::from(error).status(), if is_later { 503 } else { 500 }, "{command} {answer}");
        // It tries once, and the next mail finds no trace of it.
        assert_eq!(fake.count("HELLO"), 1);
        fake.answers.lock().unwrap().clear();
        mailer.send(&mail()).await.unwrap();
        assert_eq!((fake.count("HELLO"), fake.count("NOOP")), (2, 0), "{command} {answer}");
    }
    // Nobody is there.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = MailConfig { port: Some(port), tls: Tls::None, ..MailConfig::new("127.0.0.1", "test@example.org") };
    let mailer = Mailer::new(&config).unwrap();
    assert_eq!(mailer.send(&mail()).await, Err(MailError::Unreachable));
    assert!(mailer.ping().await.is_err());
}

#[tokio::test]
async fn connections() {
    let fake = Fake::start().await;
    let mailer = Mailer::new(&MailConfig { connections: 2, ..fake.config.clone() }).unwrap();
    mailer.ping().await.unwrap();
    for _ in 0..5 {
        mailer.send(&mail()).await.unwrap();
    }
    assert_eq!((fake.count("HELLO"), fake.count("NOOP")), (1, 5));
    // One that the server has closed since costs no mail.
    fake.answer("NOOP", "cut");
    mailer.send(&mail()).await.unwrap();
    assert_eq!((fake.count("HELLO"), fake.count("END")), (2, 6));
    fake.answers.lock().unwrap().clear();

    // Nor does one that nobody has used for long, which is not even asked.
    let asked = fake.count("NOOP");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    mailer.send(&mail()).await.unwrap();
    assert_eq!((fake.count("HELLO"), fake.count("NOOP")), (3, asked));

    // No more than two at once, and who waits for too long hears of it.
    fake.answer("END", "silent");
    let all: Vec<_> = (0..2)
        .map(|_| {
            let mailer = mailer.clone();
            tokio::spawn(async move { mailer.send(&mail()).await })
        })
        .collect();
    sleep(Duration::from_millis(100)).await;
    let short = Mailer::new(&MailConfig { connections: 1, ..fake.config.clone() }).unwrap();
    let (one, two) = tokio::join!(async { short.send(&mail()).await }, async {
        sleep(Duration::from_millis(20)).await;
        short.send(&mail()).await
    });
    assert_eq!(one, Err(MailError::Unsure));
    assert!(matches!(two, Err(MailError::Busy | MailError::Unsure)), "{two:?}");
    assert_eq!(fake.count("HELLO"), if two == Err(MailError::Busy) { 5 } else { 6 });
    for one in all {
        assert_eq!(one.await.unwrap(), Err(MailError::Unsure));
    }
}

/// The caller is gone in the middle: the mail arrives, and the next one is not mixed with it.
#[tokio::test]
async fn a_caller_that_leaves() {
    let fake = Fake::start().await;
    let mailer = Mailer::new(&fake.config).unwrap();
    fake.answer("DATA", "silent");
    let call = {
        let mailer = mailer.clone();
        tokio::spawn(async move { mailer.send(&mail()).await })
    };
    while fake.count("DATA") == 0 {
        sleep(Duration::from_millis(5)).await;
    }
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    fake.answers.lock().unwrap().clear();
    mailer.send(&mail()).await.unwrap();
    assert_eq!((fake.count("HELLO"), fake.count("END")), (2, 1));

    let mailbox = TestMailbox::start().await;
    let mailer = Mailer::new(&mailbox.config()).unwrap();
    for _ in 0..50 {
        let _ = tokio::time::timeout(Duration::from_micros(1), mailer.send(&mail())).await;
    }
    for _ in 0..100 {
        if mailbox.received().len() == 50 {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(mailbox.received().len(), 50);
}

/// A server that cannot encrypt gets nothing.
#[tokio::test]
async fn no_way_back_to_plain_text() {
    let login = Some(("hunter1".to_string(), "hunter2".to_string()));
    for tls in [Tls::StartTls, Tls::Implicit] {
        let fake = Fake::start().await;
        let mailer = Mailer::new(&MailConfig { tls, login: login.clone(), ..fake.config.clone() }).unwrap();
        assert_eq!(mailer.send(&mail()).await, Err(MailError::Unreachable), "{tls:?}");
        assert_eq!((fake.count("AUTH"), fake.count("MAIL")), (0, 0));
    }
}

#[test]
fn settings() {
    let config = MailConfig::new("127.0.0.1", "nobody");
    assert!(Mailer::new(&config).unwrap_err().to_string().contains("MAIL_FROM"));
    let login = Some(("a".to_string(), "b".to_string()));
    let config = MailConfig { tls: Tls::None, login, ..MailConfig::new("192.0.2.1", "a@example.org") };
    assert!(Mailer::new(&config).unwrap_err().to_string().contains("plain text"));
    let config = MailConfig { ca_file: Some("/nowhere".into()), ..MailConfig::new("127.0.0.1", "a@example.org") };
    assert!(Mailer::new(&config).unwrap_err().to_string().contains("SMTP_CA_FILE"));
}
