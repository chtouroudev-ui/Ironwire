//! Against a real OpenLDAP, which `scripts/ldap.sh start` starts, and against servers that
//! do not behave.

use ironwire_ldap::{Directory, DirectoryError, LdapConfig, Tls};
use ironwire_web::{AppError, PeerAddr};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const PEOPLE: &str = "ou=people,dc=example,dc=org";

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: run scripts/ldap.sh start"))
}

/// The password of a person.
fn of(person: &str) -> String {
    format!("{}-{person}", variable("TEST_LDAP_PASSWORD"))
}

fn config() -> LdapConfig {
    LdapConfig {
        ca_file: Some(variable("TEST_LDAP_CA").into()),
        login: Some(("cn=app,dc=example,dc=org".to_string(), variable("TEST_LDAP_PASSWORD"))),
        group_base: Some("ou=groups,dc=example,dc=org".to_string()),
        ..LdapConfig::new("ldap://localhost:55448", PEOPLE)
    }
}

fn directory(change: impl FnOnce(&mut LdapConfig)) -> Directory {
    let mut config = config();
    change(&mut config);
    Directory::new(&config).unwrap()
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn who_can_sign_in() {
    let password = of("ada");
    for url in ["ldap://localhost:55448", "ldaps://localhost:55449"] {
        let directory = directory(|it| it.url = url.to_string());
        directory.check().await.unwrap();
        let ada = directory.sign_in(None, "ada", &password).await.unwrap().expect("ada");
        assert_eq!(ada.dn, format!("cn=Ada,{PEOPLE}"));
        assert_eq!(ada.groups, ["admins", "staff"]);
        assert_eq!((ada.attribute("CN"), ada.attribute("mail")), (Some("Ada"), Some("ada@example.org")));
        assert_eq!(ada.attribute("userPassword"), None);
        let user = ada.user();
        assert_eq!((user.subject(), user.issuer()), (&*ada.id, &*format!("ldap:{PEOPLE}")));
        assert!(user.has_role("admins") && !user.has_role("nobody of these") && ada.id.len() == 36);
        // However it is written, it is the same person.
        assert_eq!(directory.sign_in(None, "ADA", &password).await.unwrap().unwrap().id, ada.id);
    }
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn who_cannot() {
    let directory = directory(|_| {});
    let ada = of("ada");
    for (name, password) in [
        ("ada", ""),
        ("ada", "wrong"),
        ("ada", of("bob").as_str()),
        ("nobody", &ada),
        ("nobody", ""),
        ("", &ada),
        ("*", &ada),
        ("a*", &ada),
        ("ada)(uid=*", &ada),
        ("ada\0", &ada),
        ("ada\n", &ada),
        ("carol", "x"),
        ("carol", ""),
        (&"a".repeat(300), &ada),
        ("ada", &"a".repeat(2000)),
        // Somebody in the directory, but not one of the people.
        ("app", &variable("TEST_LDAP_PASSWORD")),
    ] {
        assert!(directory.sign_in(None, name, password).await.unwrap().is_none(), "{name:?}");
    }
    for name in ["*", "a*", "", "nobody"] {
        assert!(directory.find(name).await.unwrap().is_none(), "{name:?}");
    }
}

/// Everything in this name means something in a filter, and in a DN.
#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn an_odd_name() {
    let bob = directory(|_| {}).sign_in(None, r"bob(*)\", &of("bob")).await.unwrap().expect("bob");
    assert_eq!((bob.attribute("cn"), &*bob.groups), (Some("Bob (the *)"), &["admins".to_string()][..]));
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn two_of_one_name() {
    let directory = directory(|_| {});
    assert_eq!(directory.sign_in(None, "twin", &of("twin")).await.unwrap_err(), DirectoryError::Ambiguous);
    assert_eq!(directory.find("twin").await.unwrap_err(), DirectoryError::Ambiguous);
}

/// The server locks an account after three wrong passwords. Then the right one is of no use.
/// While one client keeps 200 sign-ins waiting at a directory that is slow, those of the
/// others go on.
#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn one_client_does_not_keep_the_others_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let mut server = TcpStream::connect("127.0.0.1:55448").await.unwrap();
                let _ = copy_bidirectional(&mut stream, &mut server).await;
            });
        }
    });
    let directory = directory(|it| it.url = format!("ldap://localhost:{port}"));
    let from = |last: usize| Some(PeerAddr(SocketAddr::new([192, 0, 2, last as u8].into(), 1)));
    let mut crowd = tokio::task::JoinSet::new();
    for _ in 0..200 {
        let directory = directory.clone();
        crowd.spawn(async move {
            loop {
                let _ = directory.sign_in(from(1), "nobody", "wrong").await;
            }
        });
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut honest = tokio::task::JoinSet::new();
    for client in 2..32 {
        let (directory, password) = (directory.clone(), of("ada"));
        honest.spawn(async move { directory.sign_in(from(client), "ada", &password).await });
    }
    while let Some(one) = honest.join_next().await {
        assert!(one.unwrap().expect("a place").is_some());
    }
    // Nobody else has a place that the application needs for itself.
    directory.check().await.unwrap();
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn a_locked_account() {
    let directory = directory(|_| {});
    for _ in 0..3 {
        assert!(directory.sign_in(None, "dan", "wrong").await.unwrap().is_none());
    }
    assert!(directory.sign_in(None, "dan", &of("dan")).await.unwrap().is_none());
    assert!(directory.find("dan").await.unwrap().is_some());
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn settings_that_do_not_fit() {
    let ada = of("ada");
    let try_it =
        async |change: fn(&mut LdapConfig)| directory(change).sign_in(None, "ada", &ada).await.map(|it| it.map(drop));
    let wrong = |it: &mut LdapConfig| it.login = Some(("cn=app,dc=example,dc=org".into(), "wrong".into()));
    assert_eq!(try_it(wrong).await, Err(DirectoryError::Login));
    assert_eq!(directory(wrong).check().await, Err(DirectoryError::Login));
    // As nobody, there is nothing to see here.
    assert!(matches!(try_it(|it| it.login = None).await, Ok(None) | Err(DirectoryError::Refused(32))));
    assert_eq!(try_it(|it| it.id_attribute = "telephoneNumber".into()).await, Err(DirectoryError::NoId));
    assert_eq!(try_it(|it| it.user_base = "ou=none,dc=example,dc=org".into()).await, Err(DirectoryError::Refused(32)));
    let nobody = directory(|it| it.group_base = None).sign_in(None, "ada", &ada).await.unwrap().unwrap();
    assert!(nobody.groups.is_empty());
    assert_eq!(AppError::from(DirectoryError::Login).status(), 500);
    assert_eq!(AppError::from(DirectoryError::Unreachable).status(), 503);
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn only_the_right_server() {
    let ada = of("ada");
    let refused = async |change: fn(&mut LdapConfig)| {
        let result = directory(change).sign_in(None, "ada", &ada).await;
        assert_eq!(result.unwrap_err(), DirectoryError::Unreachable);
    };
    for port in ["ldap://127.0.0.1:55448", "ldaps://127.0.0.1:55449"] {
        // The certificate is for `localhost`.
        let result = directory(|it| it.url = port.to_string()).sign_in(None, "ada", &ada).await;
        assert_eq!(result.unwrap_err(), DirectoryError::Unreachable, "{port}");
    }
    // The certificates of the system.
    refused(|it| it.ca_file = None).await;
    refused(|it| (it.ca_file, it.url) = (None, "ldaps://localhost:55449".to_string())).await;
    let missing = LdapConfig { ca_file: Some("/none".into()), ..config() };
    assert!(Directory::new(&missing).is_err());
    let empty = LdapConfig { ca_file: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into()), ..config() };
    assert!(Directory::new(&empty).is_err());
}

/// A way to the server that can be cut.
async fn relay(address: Option<SocketAddr>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind(address.unwrap_or("127.0.0.1:0".parse().unwrap())).await.unwrap();
    let address = listener.local_addr().unwrap();
    let work = async move {
        let mut all = tokio::task::JoinSet::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            all.spawn(async move {
                let mut server = TcpStream::connect("127.0.0.1:55448").await.unwrap();
                let _ = copy_bidirectional(&mut stream, &mut server).await;
            });
        }
    };
    (address, tokio::spawn(work))
}

#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn the_server_goes_and_comes_back() {
    let (address, line) = relay(None).await;
    let directory = directory(|it| it.url = format!("ldap://localhost:{}", address.port()));
    let ada = of("ada");
    assert!(directory.sign_in(None, "ada", &ada).await.unwrap().is_some());
    line.abort();
    let _ = line.await;
    let error = directory.sign_in(None, "ada", &ada).await.unwrap_err();
    assert!(error.is_temporary(), "{error}");
    let (_, line) = relay(Some(address)).await;
    assert!(directory.sign_in(None, "ada", &ada).await.unwrap().is_some());
    line.abort();
}

/// How long an answer takes must not say who is in the directory.
#[tokio::test]
#[ignore = "needs OpenLDAP"]
async fn the_same_questions_for_nobody() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sent = Arc::<Mutex<Vec<u8>>>::default();
    let all = sent.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let all = all.clone();
            tokio::spawn(async move {
                let (mut from, mut back) = stream.into_split();
                let (mut answers, mut to) = TcpStream::connect("127.0.0.1:55448").await.unwrap().into_split();
                tokio::spawn(async move { tokio::io::copy(&mut answers, &mut back).await });
                let mut buffer = [0; 4096];
                while let Ok(count @ 1..) = from.read(&mut buffer).await {
                    all.lock().unwrap().extend(&buffer[..count]);
                    to.write_all(&buffer[..count]).await.unwrap();
                }
            });
        }
    });
    let directory = directory(|it| (it.tls, it.url) = (Tls::None, format!("ldap://localhost:{port}")));
    let mut counts = Vec::new();
    for name in ["ada", "nobody"] {
        assert!(directory.sign_in(None, name, "wrong").await.unwrap().is_none());
        let sent = std::mem::take(&mut *sent.lock().unwrap());
        let count = |text: &str| sent.windows(text.len()).filter(|it| *it == text.as_bytes()).count();
        counts.push((count("ou=groups"), count("wrong")));
    }
    assert_eq!(counts, [(1, 1), (1, 1)]);
}

/// Many at once: nobody gets the answer of another one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs OpenLDAP"]
async fn many_at_once() {
    let directory = directory(|it| it.connections = 4);
    let all = (0..60).map(|number| {
        let directory = directory.clone();
        tokio::spawn(async move {
            let (name, password) =
                [("ada", of("ada")), (r"bob(*)\", of("bob")), ("ada", of("bob"))][number % 3].clone();
            let found = directory
                .sign_in(None, name, &password)
                .await
                .unwrap()
                .map(|it| it.attribute("cn").unwrap().to_string());
            assert_eq!(found.as_deref(), [Some("Ada"), Some("Bob (the *)"), None][number % 3]);
        })
    });
    for one in all.collect::<Vec<_>>() {
        one.await.unwrap();
    }
}

/// A server that answers each connection with these bytes and says no more, and what it got.
async fn fake(answer: &'static [u8]) -> (LdapConfig, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::<Mutex<Vec<u8>>>::default();
    let all = got.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let all = all.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                while let Ok(count @ 1..) = stream.read(&mut buffer).await {
                    all.lock().unwrap().extend(&buffer[..count]);
                    if !answer.is_empty() && stream.write_all(answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    let config = LdapConfig {
        login: Some(("cn=app".to_string(), "hunter2".to_string())),
        timeout: Duration::from_secs(2),
        ..LdapConfig::new(format!("ldap://localhost:{port}"), PEOPLE)
    };
    (config, got)
}

/// A server, or somebody on the way, that says it has no TLS.
#[tokio::test]
async fn no_password_without_encryption() {
    // The answer to the first request, STARTTLS: a protocol error.
    let (config, got) = fake(&[0x30, 0x0c, 2, 1, 1, 0x78, 7, 0x0a, 1, 2, 4, 0, 4, 0]).await;
    let error = Directory::new(&config).unwrap().sign_in(None, "ada", "s3cret").await.unwrap_err();
    assert_eq!(error, DirectoryError::Unreachable);
    let got = got.lock().unwrap().clone();
    let has = |text: &str| got.windows(text.len()).any(|it| it == text.as_bytes());
    assert!(!got.is_empty() && !has("hunter2") && !has("s3cret") && !has("ada") && !has("cn=app"));
}

#[tokio::test]
async fn a_silent_server() {
    let (config, _) = fake(&[]).await;
    let directory = Directory::new(&LdapConfig { tls: Tls::None, connections: 1, ..config }).unwrap();
    let start = Instant::now();
    let (first, second) = tokio::join!(directory.sign_in(None, "ada", "x"), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        directory.sign_in(None, "bob", "x").await
    });
    assert_eq!((first.unwrap_err(), second.unwrap_err()), (DirectoryError::Unreachable, DirectoryError::Busy));
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
}

#[tokio::test]
async fn nobody_there() {
    let config = LdapConfig { tls: Tls::None, ..LdapConfig::new("ldap://127.0.0.1:1", PEOPLE) };
    let directory = Directory::new(&config).unwrap();
    assert_eq!(directory.sign_in(None, "ada", "x").await.unwrap_err(), DirectoryError::Unreachable);
    // It does not even ask.
    for (name, password) in [("ada", ""), ("", "x"), ("ada\0", "x"), ("ada\n", "x"), (&"a".repeat(257), "x")] {
        assert!(directory.sign_in(None, name, password).await.unwrap().is_none(), "{name:?}");
    }
}
