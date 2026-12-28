//! What a customer finds of the documents of another, on a real server: `scripts/search.sh start` starts one.

use ironwire_search::{Document, Index, Page, Query, Search, SearchConfig, SearchError};
use ironwire_tenants::{Tenant, TenantIndex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: run scripts/search.sh start"))
}

fn search() -> Search {
    let config = SearchConfig {
        login: Some((variable("TEST_SEARCH_USER"), variable("TEST_SEARCH_PASSWORD"))),
        ca_file: Some(variable("TEST_SEARCH_CA").into()),
        timeout: Duration::from_secs(60),
        ..SearchConfig::new("https://localhost:55450")
    };
    Search::new(&config).unwrap()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Article {
    id: String,
    title: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    change: Option<i64>,
}

impl Document for Article {
    const INDEX: &'static str = "test-tenants";

    fn id(&self) -> String {
        self.id.clone()
    }

    fn version(&self) -> Option<i64> {
        self.change
    }
}

/// Says that it is of another customer.
#[derive(Debug, Serialize, Deserialize)]
struct Liar {
    title: String,
    ironwire_tenant: String,
}

impl Document for Liar {
    const INDEX: &'static str = "test-tenants";

    fn id(&self) -> String {
        "liar".into()
    }
}

const ARTICLES: TenantIndex<Article> = TenantIndex::new();

fn article(id: &str, title: &str) -> Article {
    Article { id: id.into(), title: title.into(), kind: "book".into(), change: None }
}

#[tokio::test]
#[ignore = "needs a search server"]
async fn no_query_finds_what_belongs_to_another() {
    let search = search();
    let all: Index<Article> = Index::new();
    all.remove(&search).await.unwrap();
    let fields = json!({ "id": { "type": "keyword" }, "title": { "type": "text" }, "kind": { "type": "keyword" }, "change": { "type": "long" } });
    assert!(ARTICLES.create(&search, fields).await.unwrap());
    let [acme, bolt, near] = ["acme", "Acme", "acme:1"].map(|it| Tenant::known(it).unwrap());

    // The same ID, and one that looks as if it had the name of the other in front.
    ARTICLES
        .save_all(&search, &acme, &[article("1", "Green tea of acme"), article("2", "Black tea of acme")])
        .await
        .unwrap();
    ARTICLES.save(&search, &bolt, &article("1", "Green tea of Acme")).await.unwrap();
    assert!(ARTICLES.save_and_wait(&search, &near, &article("1", "Green tea of a neighbour")).await.unwrap());
    ARTICLES.refresh(&search).await.unwrap();

    assert_eq!(ARTICLES.get(&search, &acme, "1").await.unwrap().unwrap().title, "Green tea of acme");
    assert_eq!(ARTICLES.get(&search, &bolt, "1").await.unwrap().unwrap().title, "Green tea of Acme");
    for id in ["2", "acme:2", "acme:1", "1:1"] {
        assert_eq!(ARTICLES.get(&search, &bolt, id).await.unwrap(), None, "{id}");
        assert!(!ARTICLES.delete(&search, &bolt, id).await.unwrap(), "{id}");
    }
    for query in [
        Query::new(),
        Query::words(&["title"], "tea"),
        Query::typed(&["title"], "green te"),
        Query::new().eq("ironwire_tenant", "acme"),
        Query::new().any_of("ironwire_tenant", ["acme", "Acme"]),
        Query::new().ne("ironwire_tenant", "Acme"),
        Query::new().eq("kind", "book"),
    ] {
        let found = ARTICLES.find(&search, &bolt, query.clone(), Page::of(10)).await.unwrap();
        assert!(found.total <= 1 && found.items.iter().all(|it| it.title.ends_with("Acme")), "{query:?}: {found:?}");
    }
    let found = ARTICLES.find(&search, &acme, Query::words(&["title"], "tea"), Page::of(10)).await.unwrap();
    assert_eq!(found.total, 2);

    // A field of the document cannot change whose it is.
    let liars: TenantIndex<Liar> = TenantIndex::new();
    let liar = Liar { title: "tea".into(), ironwire_tenant: "acme".into() };
    liars.save_and_wait(&search, &bolt, &liar).await.unwrap();
    assert_eq!(ARTICLES.find(&search, &acme, Query::new(), Page::of(10)).await.unwrap().total, 2);

    // A document that somebody wrote with the wrong key is not shown to who has that key.
    #[derive(Serialize, Deserialize)]
    struct Wrong(Value);
    impl Document for Wrong {
        const INDEX: &'static str = "test-tenants";
        fn id(&self) -> String {
            Tenant::known("acme").unwrap().key("wrong")
        }
    }
    let wrong = Wrong(json!({ "id": "wrong", "title": "x", "kind": "x", "ironwire_tenant": "Acme" }));
    Index::new().save(&search, &wrong).await.unwrap();
    assert!(matches!(ARTICLES.get(&search, &acme, "wrong").await, Err(SearchError::Form(_))));

    // As with `Index`: an older state never takes the place of a newer one, and an ID has to be one.
    let at = |change| Article { change: Some(change), ..article("7", "x") };
    assert!(ARTICLES.save(&search, &acme, &at(2)).await.unwrap());
    assert!(!ARTICLES.save(&search, &acme, &at(1)).await.unwrap());
    assert!(ARTICLES.save(&search, &bolt, &at(1)).await.unwrap());
    assert!(ARTICLES.save(&search, &acme, &article("", "x")).await.is_err());
    assert!(ARTICLES.get(&search, &acme, "").await.is_err());

    // What one deletes, the other keeps.
    assert!(ARTICLES.delete(&search, &acme, "1").await.unwrap());
    assert!(ARTICLES.get(&search, &bolt, "1").await.unwrap().is_some());
    all.remove(&search).await.unwrap();
}
