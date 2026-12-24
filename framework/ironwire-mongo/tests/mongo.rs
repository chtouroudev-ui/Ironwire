//! Against a real MongoDB: scripts/test-mongo.sh starts one and runs these.

use ironwire_mongo::testing::TestDatabase;
use ironwire_mongo::{Bson, Entity, Filter, Mongo, MongoConfig, MongoError, ObjectId, Page, Repository};
use ironwire_test::TestClient;
use ironwire_web::{AppError, Json, Router, State, StatusCode, get};
use mongodb::bson::{Document, Regex, doc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Item {
    #[serde(rename = "_id")]
    id: ObjectId,
    name: String,
    stock: i64,
    version: i64,
}

impl Entity for Item {
    const COLLECTION: &'static str = "items";
    type Id = ObjectId;
}

/// Its values can be anything.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Loose {
    #[serde(rename = "_id")]
    id: Option<i32>,
    value: Bson,
}

impl Entity for Loose {
    const COLLECTION: &'static str = "loose";
    type Id = Bson;
}

const ITEMS: Repository<Item> = Repository::new();
const LOOSE: Repository<Loose> = Repository::new();

fn item(name: &str, stock: i64) -> Item {
    Item { id: ObjectId::new(), name: name.to_string(), stock, version: 1 }
}

/// The first document of a collection takes the longest.
async fn first(test: &TestDatabase) {
    let db = test.connect().await;
    ITEMS.insert(&db, &item("first of all", 1)).await.unwrap();
    db.close().await;
}

fn all() -> Filter {
    Filter::new()
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn repository() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    ITEMS.unique_index(&db, &["name"]).await.unwrap();
    // It is there already.
    ITEMS.unique_index(&db, &["name"]).await.unwrap();
    ITEMS.index(&db, &["stock", "version"]).await.unwrap();

    let mut one = item("one", 1);
    assert_eq!(ITEMS.find_by_id(&db, one.id).await.unwrap(), None);
    ITEMS.insert(&db, &one).await.unwrap();
    assert_eq!(ITEMS.find_by_id(&db, one.id).await.unwrap(), Some(one.clone()));
    let taken = ITEMS.insert(&db, &one).await.unwrap_err();
    assert!(taken.is_duplicate() && !taken.is_temporary());

    // `save` writes it, whether it is there or not; `replace` only if it is.
    one.stock = 5;
    ITEMS.save(&db, &one).await.unwrap();
    let two = item("two", 2);
    let none = ITEMS.replace(&db, &two).await.unwrap_err();
    assert!(none.is_missing());
    assert_eq!(AppError::from(none).status(), 404);
    assert_eq!(ITEMS.count(&db, all()).await.unwrap(), 1);
    ITEMS.save(&db, &two).await.unwrap();
    ITEMS.replace(&db, &Item { stock: 3, ..two.clone() }).await.unwrap();
    assert_eq!(ITEMS.find_by_id(&db, two.id).await.unwrap().unwrap().stock, 3);
    assert_eq!(ITEMS.find_by_id(&db, one.id).await.unwrap().unwrap().stock, 5);

    // The value of a unique field is taken, in each way to write it.
    let same = Item { name: "one".to_string(), ..two.clone() };
    for error in [
        ITEMS.save(&db, &same).await.unwrap_err(),
        ITEMS.replace(&db, &same).await.unwrap_err(),
        ITEMS.insert(&db, &item("one", 0)).await.unwrap_err(),
    ] {
        // The database says which value it is; the log does not.
        assert!(error.is_duplicate() && !error.to_string().contains("one"), "{error}");
        assert_eq!(AppError::from(error).status(), 409);
    }

    assert!(ITEMS.delete(&db, one.id).await.unwrap());
    assert!(!ITEMS.delete(&db, one.id).await.unwrap());
    assert_eq!(ITEMS.count(&db, all()).await.unwrap(), 1);

    // The driver would give it a key that nobody gets to know.
    let nameless = Loose { id: None, value: Bson::Null };
    for error in [LOOSE.insert(&db, &nameless).await.unwrap_err(), LOOSE.save(&db, &nameless).await.unwrap_err()] {
        assert!(error.to_string().contains("_id"), "{error}");
        assert_eq!(AppError::from(error).status(), 500);
    }
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn find() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    for (name, stock) in [("a", 1), ("b", 2), ("c", 2), ("d", 3), ("e", 4)] {
        ITEMS.insert(&db, &item(name, stock)).await.unwrap();
    }
    let names = async |filter: Filter, page: Page| {
        let found = ITEMS.find(&db, filter, page).await.unwrap();
        found.into_iter().map(|it| it.name).collect::<String>()
    };
    let page = || Page::of(10).sort_by("name");
    assert_eq!(names(all(), page()).await, "abcde");
    assert_eq!(names(all().eq("stock", 2), page()).await, "bc");
    assert_eq!(names(all().ne("stock", 2), page()).await, "ade");
    assert_eq!(names(all().gt("stock", 2), page()).await, "de");
    assert_eq!(names(all().gte("stock", 2), page()).await, "bcde");
    assert_eq!(names(all().lt("stock", 2), page()).await, "a");
    assert_eq!(names(all().lte("stock", 2), page()).await, "abc");
    // Two conditions on one field both count.
    assert_eq!(names(all().gt("stock", 1).lt("stock", 4), page()).await, "bcd");
    assert_eq!(names(all().any_of("name", ["a", "e", "x"]), page()).await, "ae");
    assert_eq!(names(all().any_of("name", ["a", "e"]).eq("stock", 4), page()).await, "e");
    assert_eq!(names(all().any_of("name", Vec::<String>::new()), page()).await, "");

    let order = || Page::of(2).sort_by_descending("stock").sort_by("name");
    assert_eq!(names(all(), order()).await, "ed");
    assert_eq!(names(all(), order().skip(2)).await, "bc");
    assert_eq!(names(all(), order().skip(4)).await, "a");
    assert_eq!(names(all(), Page::of(0)).await, "");
    assert_eq!(ITEMS.count(&db, all().eq("stock", 2)).await.unwrap(), 2);

    // More than one answer of the database has room for: 101 at first.
    for count in 0..250 {
        LOOSE.insert(&db, &Loose { id: Some(count), value: Bson::Null }).await.unwrap();
    }
    let found = LOOSE.find(&db, all(), Page::of(240).sort_by("_id")).await.unwrap();
    assert_eq!(found.iter().map(|it| it.id.unwrap()).collect::<Vec<_>>(), (0..240).collect::<Vec<_>>());
    db.close().await;
    test.remove().await;
}

/// What a client sends is compared, and is no part of the question.
#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn a_value_is_only_a_value() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    let evil: Vec<Bson> = vec![
        doc! { "$gt": "" }.into(),
        doc! { "$ne": Bson::Null }.into(),
        doc! { "$exists": true }.into(),
        doc! { "$where": "sleep(5000) || true" }.into(),
        doc! { "$regex": ".*" }.into(),
        doc! { "$in": ["secret"] }.into(),
        Bson::RegularExpression(Regex { pattern: ".*".try_into().unwrap(), options: "".try_into().unwrap() }),
    ];
    LOOSE.insert(&db, &Loose { id: Some(0), value: "secret".into() }).await.unwrap();
    for (count, value) in evil.iter().enumerate() {
        let with = |filter: Filter| LOOSE.count(&db, filter);
        assert_eq!(with(all().eq("value", value.clone())).await.unwrap(), 0, "{value}");
        assert_eq!(with(all().any_of("value", [value.clone()])).await.unwrap(), 0, "{value}");
        assert_eq!(with(all().ne("value", value.clone())).await.unwrap(), 1 + count as u64, "{value}");
        for wide in [all().gte("value", value.clone()), all().lte("value", value.clone())] {
            // A comparison with a pattern is refused, which is as good.
            assert!(with(wide.eq("_id", 0)).await.unwrap_or(0) == 0, "{value}");
        }
        assert_eq!(LOOSE.find_by_id(&db, value.clone()).await.unwrap(), None);
        assert!(!LOOSE.delete(&db, value.clone()).await.unwrap());
        // It can be kept and found, as what it is.
        LOOSE.insert(&db, &Loose { id: Some(1 + count as i32), value: value.clone() }).await.unwrap();
        let found = LOOSE.find(&db, all().eq("value", value.clone()), Page::of(9)).await.unwrap();
        assert_eq!(found, [Loose { id: Some(1 + count as i32), value: value.clone() }]);
    }
    assert_eq!(LOOSE.count(&db, all()).await.unwrap(), 1 + evil.len() as u64);
    // A text can have U+0000, other than in PostgreSQL.
    let zero = Loose { id: Some(99), value: "a\0b".into() };
    LOOSE.insert(&db, &zero).await.unwrap();
    assert_eq!(LOOSE.find(&db, all().eq("value", "a\0b"), Page::of(9)).await.unwrap(), [zero]);
    assert_eq!(LOOSE.count(&db, all().eq("value", "a")).await.unwrap(), 0);

    // In a handler, a type that is no text is refused before that.
    #[derive(Deserialize)]
    struct Search {
        name: String,
    }
    let app = Router::new()
        .route(
            "/",
            get(async |State(db): State<Mongo>, Json(it): Json<Search>| {
                ITEMS
                    .count(&db, Filter::new().eq("name", it.name))
                    .await
                    .map(|it| it.to_string())
                    .map_err(AppError::from)
            }),
        )
        .with_state(db.clone());
    let client = TestClient::new(app);
    let status = client.get("/").header("content-type", "application/json").body(r#"{"name":{"$gt":""}}"#).send().await;
    assert_eq!(status.status(), StatusCode::UNPROCESSABLE_ENTITY);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn no_change_is_lost() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    let start = item("one", 0);
    ITEMS.insert(&db, &start).await.unwrap();
    let id = start.id;
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                for _ in 0..10 {
                    loop {
                        let mut item = ITEMS.find_by_id(&db, id).await.unwrap().unwrap();
                        let old = Filter::new().eq("version", item.version);
                        item.version += 1;
                        item.stock += 1;
                        if ITEMS.replace_if(&db, &item, old).await.unwrap() {
                            break;
                        }
                    }
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(ITEMS.find_by_id(&db, id).await.unwrap().unwrap().stock, 80);
    // One that is not there does not come into being.
    assert!(!ITEMS.replace_if(&db, &item("two", 1), all().eq("version", 1)).await.unwrap());
    assert_eq!(ITEMS.count(&db, all()).await.unwrap(), 1);

    // All at once, one that is not there yet: `save` makes one of it.
    let new = item("three", 3);
    let tasks: Vec<_> = (0..16)
        .map(|_| {
            let (db, new) = (db.clone(), new.clone());
            tokio::spawn(async move { ITEMS.save(&db, &new).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(ITEMS.count(&db, all()).await.unwrap(), 2);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn transactions() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    let (one, two) = (item("one", 100), item("two", 0));
    ITEMS.insert(&db, &one).await.unwrap();
    ITEMS.insert(&db, &two).await.unwrap();
    let (from, to) = (one.id, two.id);
    let rounds = Arc::new(AtomicU32::new(0));
    let transfer = {
        let (db, rounds) = (db.clone(), rounds.clone());
        move |amount: i64| {
            let rounds = rounds.clone();
            let work = db.clone();
            async move {
                work.transaction(move |tx| {
                    rounds.fetch_add(1, Ordering::Relaxed);
                    Box::pin(async move {
                        let mut one = ITEMS.find_by_id(&mut *tx, from).await?.ok_or_else(AppError::not_found)?;
                        let mut two = ITEMS.find_by_id(&mut *tx, to).await?.ok_or_else(AppError::not_found)?;
                        one.stock -= amount;
                        two.stock += amount;
                        // It is undone although it is written before the check.
                        ITEMS.save(&mut *tx, &one).await?;
                        ITEMS.save(&mut *tx, &two).await?;
                        // It sees what it wrote itself.
                        let page = Page::of(9).sort_by("name");
                        let sum: i64 = ITEMS.find(&mut *tx, all(), page).await?.iter().map(|it| it.stock).sum();
                        assert_eq!((sum, ITEMS.count(tx, all()).await?), (100, 2));
                        if one.stock < 0 {
                            return Err(AppError::conflict("There are none left."));
                        }
                        Ok(())
                    })
                })
                .await
            }
        }
    };
    let stocks = async || {
        let (one, two) = (ITEMS.find_by_id(&db, from).await.unwrap(), ITEMS.find_by_id(&db, to).await.unwrap());
        (one.unwrap().stock, two.unwrap().stock)
    };
    transfer(30).await.unwrap();
    assert_eq!(stocks().await, (70, 30));
    assert_eq!(transfer(71).await.unwrap_err().status(), 409);
    assert_eq!(stocks().await, (70, 30));

    // Many at the same time: the database gives up on some, and they run once more.
    rounds.store(0, Ordering::Relaxed);
    let tasks: Vec<_> = (0..20).map(|_| tokio::spawn(transfer(1))).collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(stocks().await, (50, 50));
    assert!(rounds.load(Ordering::Relaxed) > 20, "none of them met");

    // One that panics is undone, and nobody else waits for it.
    let failed: Result<(), MongoError> = db
        .transaction(move |tx| {
            Box::pin(async move {
                ITEMS.delete(tx, from).await?;
                panic!("in a test");
            })
        })
        .await;
    assert_eq!(AppError::from(failed.unwrap_err()).status(), 500);
    transfer(1).await.unwrap();
    assert_eq!(stocks().await, (49, 51));

    // To replace what is not there undoes the rest too.
    let gone: Result<(), MongoError> = db
        .transaction(move |tx| {
            Box::pin(async move {
                assert!(ITEMS.delete(&mut *tx, from).await?);
                ITEMS.insert(&mut *tx, &item("new", 1)).await?;
                ITEMS.replace(tx, &item("none", 1)).await
            })
        })
        .await;
    assert!(gone.unwrap_err().is_missing());
    assert_eq!((stocks().await, ITEMS.count(&db, all()).await.unwrap()), ((49, 51), 2));
    db.close().await;
    test.remove().await;
}

/// The one who asked is gone: what has begun ends as it would have.
#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn a_caller_that_is_dropped() {
    let test = TestDatabase::create().await;
    first(&test).await;
    let db = test.connect().await;
    for round in 0..60 {
        let (db, new) = (db.clone(), item(&round.to_string(), 1));
        let task = tokio::spawn(async move { ITEMS.insert(&db, &new).await });
        tokio::time::sleep(Duration::from_micros(round * 40)).await;
        task.abort();
    }
    let (work, begun) = (db.clone(), Arc::new(AtomicU32::new(0)));
    let note = begun.clone();
    let task = tokio::spawn(async move {
        work.transaction::<_, MongoError, _>(move |tx| {
            let note = note.clone();
            Box::pin(async move {
                ITEMS.insert(&mut *tx, &item("first", 1)).await?;
                note.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(300)).await;
                ITEMS.insert(tx, &item("second", 1)).await
            })
        })
        .await
    });
    while begun.load(Ordering::Relaxed) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    task.abort();
    let both = || ITEMS.count(&db, all().any_of("name", ["first", "second"]));
    assert_eq!(both().await.unwrap(), 0);
    let begin = Instant::now();
    while both().await.unwrap() != 2 {
        assert!(begin.elapsed() < Duration::from_secs(5), "it was not done");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // All connections are free and work.
    let found: Vec<_> = (0..20).map(|_| ITEMS.count(&db, all())).collect();
    let counts: BTreeSet<_> = futures_util::future::try_join_all(found).await.unwrap().into_iter().collect();
    assert_eq!(counts.len(), 1);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn limits() {
    let mut test = TestDatabase::create().await;
    first(&test).await;
    test.config.operation_timeout = Duration::from_millis(700);
    test.config.pool_timeout = Duration::from_millis(300);
    test.config.pool_size = 2;
    let db = test.connect().await;

    // The database itself stops what takes too long.
    let slow = |it: mongodb::Database| async move {
        let filter = doc! { "$where": "sleep(20000) || true" };
        it.collection::<Document>("items").find_one(filter).max_time(Duration::from_millis(200)).await
    };
    let error = db.run(slow).await.unwrap_err();
    assert!(error.is_temporary(), "{error}");

    // With connections of its own: a slow machine can still be at work on the last one.
    db.close().await;
    let db = test.connect().await;

    // One that does not say so is given up on, and holds its connection until then.
    let begin = Instant::now();
    let stuck = |it: mongodb::Database| async move {
        let filter = doc! { "$where": "sleep(2500) || true" };
        it.collection::<Document>("items").find_one(filter).await
    };
    let (one, two) = tokio::join!(db.run(stuck), db.run(stuck));
    assert!(one.unwrap_err().is_temporary() && two.unwrap_err().is_temporary());
    assert!((700..1200).contains(&begin.elapsed().as_millis()), "{:?}", begin.elapsed());
    let begin = Instant::now();
    let busy = ITEMS.count(&db, all()).await.unwrap_err();
    assert!(busy.is_temporary() && busy.to_string().contains("busy"), "{busy}");
    assert!((300..600).contains(&begin.elapsed().as_millis()), "{:?}", begin.elapsed());
    let response = AppError::from(busy);
    assert_eq!(response.status(), 503);
    // Both come back once the database is done with them, however busy the machine is.
    let end = Instant::now() + Duration::from_secs(10);
    let count = loop {
        match ITEMS.count(&db, all()).await {
            Err(error) if error.is_temporary() && Instant::now() < end => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            it => break it,
        }
    };
    assert_eq!(count.unwrap(), 1);

    // A transaction that takes too long leaves nothing, also later.
    let late: Result<(), MongoError> = db
        .transaction(|tx| {
            Box::pin(async move {
                ITEMS.insert(tx, &item("late", 1)).await?;
                tokio::time::sleep(Duration::from_millis(900)).await;
                Ok(())
            })
        })
        .await;
    assert!(late.unwrap_err().is_temporary());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(ITEMS.count(&db, all()).await.unwrap(), 1);

    // `close` lets what runs end, here a transaction of two steps. After it, there is
    // an error and no waiting.
    let work = db.clone();
    let last = tokio::spawn(async move {
        work.transaction::<_, MongoError, _>(|tx| {
            Box::pin(async move {
                assert_eq!(ITEMS.count(&mut *tx, all()).await?, 1);
                tokio::time::sleep(Duration::from_millis(300)).await;
                ITEMS.count(tx, all()).await
            })
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    db.close().await;
    assert_eq!(last.await.unwrap().unwrap(), 1);
    let begin = Instant::now();
    assert!(!ITEMS.count(&db, all()).await.unwrap_err().is_temporary());
    assert!(begin.elapsed().as_millis() < 100);
    test.remove().await;
}

/// Between the application and the database.
#[derive(Clone, Copy, PartialEq)]
enum Line {
    Open,
    /// The other side is there, and says nothing.
    Silent,
    Cut,
}

async fn proxy(server: String) -> (u16, watch::Sender<Line>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (line, state) = watch::channel(Line::Open);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            if *state.borrow() == Line::Cut {
                continue;
            }
            let server = TcpStream::connect(&server).await.unwrap();
            let (from_client, to_client) = client.into_split();
            let (from_server, to_server) = server.into_split();
            for (mut from, mut to) in [(from_client, to_server), (from_server, to_client)] {
                let mut state = state.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0; 65536];
                    loop {
                        let count = tokio::select! {
                            _ = state.wait_for(|it| *it == Line::Cut) => return,
                            count = from.read(&mut buffer) => count.unwrap_or(0),
                        };
                        if count == 0 || state.wait_for(|it| *it != Line::Silent).await.is_err() {
                            return;
                        }
                        if *state.borrow() == Line::Cut || to.write_all(&buffer[..count]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    (port, line)
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn the_database_goes_away_and_comes_back() {
    let test = TestDatabase::create().await;
    first(&test).await;
    let (start, rest) = test.config.url.split_once('@').unwrap();
    let (server, rest) = rest.split_once('/').unwrap();
    let (port, line) = proxy(server.to_string()).await;
    let rest = rest.replace("replicaSet=ironwire", "directConnection=true&heartbeatFrequencyMS=500");
    let config = MongoConfig {
        url: format!("{start}@127.0.0.1:{port}/{rest}"),
        pool_timeout: Duration::from_secs(1),
        operation_timeout: Duration::from_secs(2),
        ..test.config.clone()
    };
    let db = Mongo::connect(&config).await.unwrap();
    let app = Router::new()
        .route(
            "/",
            get(async |State(db): State<Mongo>| {
                ITEMS.insert(&db, &item("x", 1)).await.map(|()| "ok").map_err(AppError::from)
            }),
        )
        .with_state(db.clone());
    let client = TestClient::new(app);
    assert_eq!(client.get("/").send().await.status(), 200);

    for state in [Line::Cut, Line::Silent] {
        line.send(state).unwrap();
        // More of them than there are connections. None waits for longer than it may.
        let begin = Instant::now();
        let all = (0..30).map(|_| async { client.get("/").send().await });
        for response in futures_util::future::join_all(all).await {
            assert_eq!(response.status(), 503);
            assert_eq!(response.header("retry-after"), "1");
        }
        assert!(begin.elapsed() < Duration::from_millis(3500), "{:?}", begin.elapsed());
        assert!(db.ping().await.is_err());
        line.send(Line::Open).unwrap();
        let begin = Instant::now();
        while client.get("/").send().await.status() != 200 {
            assert!(begin.elapsed() < Duration::from_secs(10), "it does not come back");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        db.ping().await.unwrap();
    }
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs MongoDB: scripts/test-mongo.sh"]
async fn settings() {
    let test = TestDatabase::create().await;
    let refused = async |url: &str| {
        let config = MongoConfig { pool_timeout: Duration::from_millis(500), ..MongoConfig::new(url) };
        Mongo::connect(&config).await.unwrap_err().to_string()
    };
    let url = &test.config.url;
    // No error has the password, or what stands around it.
    let password = url.split(':').nth(2).unwrap().split('@').next().unwrap();
    let nowhere = url.replace("55435", "1").replace("replicaSet=ironwire", "directConnection=true");
    let wrong = url.replace(password, "hunter2");
    for (url, what) in [
        ("postgres://a:hunter2@b/c", "not valid"),
        ("mongodb://a:hunter2@b:port/c", "not valid"),
        ("mongodb://a:hunter2@127.0.0.1", "no database"),
        (&format!("{url}&w=0"), "w=0"),
        (&nowhere, ""),
        (&wrong, "uthentication"),
        // The server has no TLS: it does not go on without.
        (&format!("{url}&tls=true"), ""),
    ] {
        let begin = Instant::now();
        let error = refused(url).await;
        assert!(begin.elapsed() < Duration::from_secs(5), "{:?}", begin.elapsed());
        assert!(error.contains(what) && !error.contains("hunter2") && !error.contains(password), "{error}");
    }
    assert!(!format!("{:?}", test.connect().await).contains(password));
    // A majority, unless the URL says something else.
    let concern = |url: String| async move {
        let db = Mongo::connect(&MongoConfig::new(url)).await.unwrap();
        db.run(|it| async move { Ok(format!("{:?}", it.write_concern().and_then(|it| it.w.clone()))) }).await.unwrap()
    };
    assert_eq!(concern(url.clone()).await, "Some(Majority)");
    assert_eq!(concern(format!("{url}&w=1")).await, "Some(Nodes(1))");
    test.remove().await;
}
