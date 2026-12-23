//! Against a real server, which `scripts/search.sh start` starts, and against servers that
//! do not behave.

use ironwire_search::{Document, Index, Page, Query, Search, SearchConfig, SearchError};
use ironwire_web::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: run scripts/search.sh start"))
}

fn config() -> SearchConfig {
    SearchConfig {
        login: Some((variable("TEST_SEARCH_USER"), variable("TEST_SEARCH_PASSWORD"))),
        ca_file: Some(variable("TEST_SEARCH_CA").into()),
        timeout: Duration::from_secs(60),
        ..SearchConfig::new("https://localhost:55450")
    }
}

/// A type of its own for each test, with an index of its own.
macro_rules! article {
    ($index:literal) => {
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        struct Article {
            id: String,
            title: String,
            text: String,
            kind: String,
            price: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            change: Option<i64>,
        }

        impl Document for Article {
            const INDEX: &'static str = $index;

            fn id(&self) -> String {
                self.id.clone()
            }

            fn version(&self) -> Option<i64> {
                self.change
            }
        }

        const ARTICLES: Index<Article> = Index::new();

        #[allow(dead_code)]
        fn article(id: &str, title: &str, text: &str, kind: &str, price: i64) -> Article {
            let [id, title, text, kind] = [id, title, text, kind].map(String::from);
            Article { id, title, text, kind, price, change: None }
        }

        /// An empty index.
        #[allow(dead_code)]
        async fn start() -> Search {
            let search = Search::new(&config()).unwrap();
            ARTICLES.remove(&search).await.unwrap();
            assert!(ARTICLES.create(&search, fields()).await.unwrap());
            search
        }
    };
}

fn fields() -> Value {
    json!({
        "id": { "type": "keyword" },
        "title": { "type": "text" },
        "text": { "type": "text" },
        "kind": { "type": "keyword" },
        "price": { "type": "long" },
        "change": { "type": "long" },
    })
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn write_and_read() {
    article!("test-write");
    let search = start().await;
    search.check().await.unwrap();
    assert!(!ARTICLES.create(&search, fields()).await.unwrap());
    // A key can have everything in it.
    for id in ["1", "a/b?c=d#e", "../test-write", "%2e%2e", "é 😀", "_doc", "a,b", "*"] {
        let it = article(id, "Tea", "", "book", 1);
        assert_eq!(ARTICLES.get(&search, id).await.unwrap(), None, "{id}");
        assert!(ARTICLES.save(&search, &it).await.unwrap());
        assert_eq!(ARTICLES.get(&search, id).await.unwrap(), Some(it.clone()));
        let other = Article { price: 2, ..it };
        ARTICLES.save(&search, &other).await.unwrap();
        assert_eq!(ARTICLES.get(&search, id).await.unwrap(), Some(other));
        assert!(ARTICLES.delete(&search, id).await.unwrap());
        assert!(!ARTICLES.delete(&search, id).await.unwrap());
        assert_eq!(ARTICLES.get(&search, id).await.unwrap(), None);
    }
    for id in ["", ".", "..", &"a".repeat(513)] {
        let it = article(id, "", "", "", 1);
        assert!(matches!(ARTICLES.save(&search, &it).await, Err(SearchError::Form(_))), "{id}");
        assert!(matches!(ARTICLES.save_all(&search, &[it]).await, Err(SearchError::Form(_))));
        assert!(ARTICLES.get(&search, id).await.is_err() && ARTICLES.delete(&search, id).await.is_err());
    }
    let it = article("now", "Now", "", "", 1);
    assert!(ARTICLES.save_and_wait(&search, &it).await.unwrap());
    assert_eq!(ARTICLES.find(&search, Query::new(), Page::of(5)).await.unwrap().items, [it]);

    assert!(ARTICLES.remove(&search).await.unwrap() && !ARTICLES.remove(&search).await.unwrap());
    // An index that is missing is a mistake, and no document that is missing.
    for error in [
        ARTICLES.get(&search, "1").await.map(drop).unwrap_err(),
        ARTICLES.find(&search, Query::new(), Page::of(1)).await.map(drop).unwrap_err(),
    ] {
        let refused = SearchError::Refused { status: 404, name: "index_not_found_exception".into() };
        assert_eq!((error.clone(), AppError::from(error).status().as_u16()), (refused, 500));
    }
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn find() {
    article!("test-find");
    let search = start().await;
    let all = [
        article("1", "Green tea", "How to make it", "book", 10),
        article("2", "Coffee", "Not as good as green tea", "book", 20),
        article("3", "Black tea", "With milk", "film", 30),
        article("4", "AND OR *", r#"{"match_all": {}}"#, "a b", 40),
    ];
    ARTICLES.save_all(&search, &all).await.unwrap();
    ARTICLES.refresh(&search).await.unwrap();
    let ids = async |query: Query| {
        let found = ARTICLES.find(&search, query, Page::of(10)).await.unwrap();
        assert_eq!(found.total as usize, found.items.len());
        found.items.into_iter().map(|it| it.id).collect::<Vec<_>>().join(" ")
    };
    let words = |words: &str| Query::words(&["title^3", "text"], words);
    // The title counts more.
    assert_eq!(ids(words("green tea")).await, "1 2");
    assert_eq!(ids(words("GREEN")).await, "1 2");
    // With a mistake, but not in the first letter.
    assert_eq!(ids(words("coffe")).await, "2");
    assert_eq!(ids(words("goffee")).await, "");
    // All words have to be there.
    assert_eq!(ids(words("milk coffee")).await, "");
    // What a client typed is only words.
    for nothing in ["", " ", "*", "title:tea", "te*", "tea OR coffee", "\"", "(", "/.*/", "\\"] {
        assert_eq!(ids(words(nothing)).await, "", "{nothing:?}");
    }
    assert_eq!(ids(Query::typed(&["title"], "gre")).await, "1");
    assert_eq!(ids(Query::typed(&["title"], "black te")).await, "3");
    assert_eq!(ids(Query::typed(&["title"], "")).await, "");

    let sorted = async |query: Query| {
        let found = ARTICLES.find(&search, query, Page::of(10).sort_by("id")).await.unwrap();
        found.items.into_iter().map(|it| it.id).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(sorted(Query::new()).await, "1 2 3 4");
    assert_eq!(sorted(Query::new().eq("kind", "book")).await, "1 2");
    assert_eq!(sorted(Query::new().ne("kind", "book")).await, "3 4");
    assert_eq!(sorted(Query::new().any_of("kind", ["film", "a b"])).await, "3 4");
    assert_eq!(sorted(Query::new().any_of("kind", [""; 0])).await, "");
    assert_eq!(sorted(Query::new().gt("price", 10).lt("price", 40)).await, "2 3");
    assert_eq!(sorted(Query::new().gte("price", 10).lte("price", 20)).await, "1 2");
    assert_eq!(ids(words("tea").eq("kind", "film")).await, "3");
    // A value from a client that looks like something else is only a value.
    let odd = json!({ "query": "book", "value": "book" });
    assert_eq!(sorted(Query::new().eq("kind", &odd)).await, "");
    assert_eq!(sorted(Query::new().any_of("kind", [&odd])).await, "");
    assert_eq!(sorted(Query::new().ne("kind", &odd)).await, "1 2 3 4");

    let page = async |page: Page| {
        let found = ARTICLES.find(&search, Query::new(), page).await.unwrap();
        (found.total, found.items.into_iter().map(|it| it.price).collect::<Vec<_>>())
    };
    assert_eq!(page(Page::of(2).sort_by("price")).await, (4, vec![10, 20]));
    assert_eq!(page(Page::of(2).skip(2).sort_by("price")).await, (4, vec![30, 40]));
    assert_eq!(page(Page::of(1).sort_by_descending("price")).await, (4, vec![40]));
    assert_eq!(page(Page::of(0)).await, (4, vec![]));
    let far = ARTICLES.find(&search, Query::new(), Page::of(1).skip(10_000)).await.unwrap_err();
    assert!(matches!(far, SearchError::Refused { status: 400, .. }), "{far}");
    ARTICLES.remove(&search).await.unwrap();
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn an_old_state_does_not_come_back() {
    article!("test-version");
    let search = start().await;
    let state = |change: i64| Article { change: Some(change), price: change, ..article("1", "", "", "", 0) };
    assert!(ARTICLES.save(&search, &state(5)).await.unwrap());
    assert!(!ARTICLES.save(&search, &state(4)).await.unwrap());
    ARTICLES.save_all(&search, &[state(3), Article { id: "2".into(), ..state(1) }]).await.unwrap();
    assert_eq!(ARTICLES.get(&search, "1").await.unwrap().unwrap().price, 5);
    assert!(ARTICLES.get(&search, "2").await.unwrap().is_some());
    // The same one again is fine.
    assert!(ARTICLES.save(&search, &state(5)).await.unwrap());
    ARTICLES.save_all(&search, &[state(6)]).await.unwrap();
    assert_eq!(ARTICLES.get(&search, "1").await.unwrap().unwrap().price, 6);
    ARTICLES.remove(&search).await.unwrap();
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn what_does_not_fit() {
    article!("test-fit");
    let search = start().await;
    ARTICLES.remove(&search).await.unwrap();
    let mut other = fields();
    other.as_object_mut().unwrap().remove("change");
    other["price"] = json!({ "type": "byte" });
    ARTICLES.create(&search, other).await.unwrap();
    // A field that the index does not have, and a number that is too large for it.
    let new_field = Article { change: Some(1), ..article("a", "s3cret", "", "", 1) };
    let large = article("b", "s3cret", "", "", 1000);
    for it in [&new_field, &large] {
        let error = ARTICLES.save(&search, it).await.unwrap_err();
        assert!(matches!(error, SearchError::Refused { status: 400, .. }) && !error.to_string().contains("s3cret"));
    }
    let good = article("c", "", "", "", 1);
    let SearchError::NotSaved(bad) = ARTICLES.save_all(&search, &[large, good, new_field]).await.unwrap_err() else {
        panic!("not all were good");
    };
    assert_eq!(bad.iter().map(|it| &*it.0).collect::<Vec<_>>(), ["b", "a"]);
    assert!(bad.iter().all(|it| it.1.ends_with("_exception")), "{bad:?}");
    assert!(ARTICLES.get(&search, "c").await.unwrap().is_some());
    ARTICLES.save_all(&search, &[]).await.unwrap();

    // The same documents, read as another type.
    #[derive(Debug, Serialize, Deserialize)]
    struct Other {
        name: String,
    }
    impl Document for Other {
        const INDEX: &'static str = Article::INDEX;
        fn id(&self) -> String {
            self.name.clone()
        }
    }
    ARTICLES.refresh(&search).await.unwrap();
    let others = Index::<Other>::new();
    assert!(matches!(others.get(&search, "c").await, Err(SearchError::Form(_))));
    assert!(matches!(others.find(&search, Query::new(), Page::of(1)).await, Err(SearchError::Form(_))));
    ARTICLES.remove(&search).await.unwrap();
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn only_the_right_server_and_password() {
    let check = async |config: SearchConfig| Search::new(&config).unwrap().check().await;
    check(config()).await.unwrap();
    // The certificates of the system.
    assert_eq!(check(SearchConfig { ca_file: None, ..config() }).await, Err(SearchError::Unreachable));
    // The certificate is not for this name.
    let (address, _line) = relay("127.0.0.2:0".parse().unwrap()).await;
    let other = SearchConfig { url: format!("https://{address}"), ..config() };
    assert_eq!(check(other).await, Err(SearchError::Unreachable));
    let wrong = Some((variable("TEST_SEARCH_USER"), "wrong".to_string()));
    for login in [wrong, None] {
        let error = check(SearchConfig { login, ..config() }).await.unwrap_err();
        assert!(matches!(error, SearchError::Refused { status: 401, .. }), "{error}");
        assert_eq!(AppError::from(error).status(), 500);
    }
    for file in ["/none", concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")] {
        assert!(Search::new(&SearchConfig { ca_file: Some(file.into()), ..config() }).is_err());
    }
}

/// A way to the server that can be cut.
async fn relay(address: SocketAddr) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind(address).await.unwrap();
    let address = listener.local_addr().unwrap();
    let work = async move {
        let mut all = tokio::task::JoinSet::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            all.spawn(async move {
                let mut server = TcpStream::connect("127.0.0.1:55450").await.unwrap();
                let _ = copy_bidirectional(&mut stream, &mut server).await;
            });
        }
    };
    (address, tokio::spawn(work))
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn the_server_goes_and_comes_back() {
    let (address, line) = relay("127.0.0.1:0".parse().unwrap()).await;
    let search =
        Search::new(&SearchConfig { url: format!("https://localhost:{}", address.port()), ..config() }).unwrap();
    search.check().await.unwrap();
    line.abort();
    let _ = line.await;
    for _ in 0..3 {
        let error = search.check().await.unwrap_err();
        assert_eq!((&error, AppError::from(error.clone()).status().as_u16()), (&SearchError::Unreachable, 503));
    }
    let (_, _line) = relay(address).await;
    search.check().await.unwrap();
}

/// A server that answers each request with this body, or never. Returns how many there were
/// at the same time at most.
async fn fake(status: &'static str, body: &'static str) -> SearchConfig {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0; 8192];
                while let Ok(1..) = stream.read(&mut buffer).await {
                    if !status.is_empty() {
                        let head =
                            format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = stream.write_all((head + body).as_bytes()).await;
                        return;
                    }
                }
            });
        }
    });
    SearchConfig { timeout: Duration::from_secs(2), ..SearchConfig::new(format!("http://{address}")) }
}

#[tokio::test]
async fn answers_that_are_not_whole() {
    article!("fake");
    let find = async |status, body| {
        let search = Search::new(&fake(status, body).await).unwrap();
        ARTICLES.find(&search, Query::new(), Page::of(1)).await.map(|it| it.total)
    };
    let whole = r#"{"timed_out":false,"_shards":{"failed":0},"hits":{"total":{"value":7},"hits":[]}}"#;
    assert_eq!(find("200 OK", whole).await, Ok(7));
    for part in [
        r#"{"timed_out":true,"_shards":{"failed":0},"hits":{"total":{"value":7},"hits":[]}}"#,
        r#"{"timed_out":false,"_shards":{"failed":1},"hits":{"total":{"value":7},"hits":[]}}"#,
        r#"{}"#,
    ] {
        assert_eq!(find("200 OK", part).await, Err(SearchError::Incomplete), "{part}");
    }
    for status in ["429 Too Many Requests", "503 Service Unavailable", "502 Bad Gateway"] {
        assert!(find(status, "<html>").await.unwrap_err().is_temporary());
    }
    for (status, body) in [("200 OK", "<html>"), ("200 OK", r#"{"timed_out":false,"_shards":{"failed":0}}"#)] {
        assert!(matches!(find(status, body).await, Err(SearchError::Form(_))));
    }
    // A 404 of something else, such as a proxy, is no document that is missing.
    for body in ["<html>", "{}", r#"{"error":"no handler"}"#] {
        let search = Search::new(&fake("404 Not Found", body).await).unwrap();
        assert!(ARTICLES.get(&search, "1").await.is_err() && ARTICLES.delete(&search, "1").await.is_err());
        assert!(ARTICLES.remove(&search).await.is_err());
    }
    // Nor is an index there because it could not be made.
    let refused = fake("400 Bad Request", r#"{"error":{"type":"mapper_parsing_exception"}}"#).await;
    assert!(ARTICLES.create(&Search::new(&refused).unwrap(), fields()).await.is_err());
    // Fewer answers than documents.
    let search = Search::new(&fake("200 OK", r#"{"errors":false,"items":[]}"#).await).unwrap();
    assert!(ARTICLES.save_all(&search, &[article("1", "", "", "", 1)]).await.is_err());
}

#[tokio::test]
async fn a_silent_server() {
    let config = SearchConfig { connections: 1, ..fake("", "").await };
    let search = Search::new(&config).unwrap();
    let start = Instant::now();
    let (first, second) = tokio::join!(search.check(), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        search.check().await
    });
    assert_eq!((first.unwrap_err(), second.unwrap_err()), (SearchError::Unreachable, SearchError::Busy));
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());

    // The limit counts from the start of the wait for a turn, and not from its end.
    let late = async {
        tokio::time::sleep(Duration::from_millis(1300)).await;
        let start = Instant::now();
        assert_eq!(search.check().await.unwrap_err(), SearchError::Unreachable);
        assert!(start.elapsed() < Duration::from_millis(2350), "{:?}", start.elapsed());
    };
    let (first, ()) = tokio::join!(search.check(), late);
    assert_eq!(first.unwrap_err(), SearchError::Unreachable);
}
