//! The whole application against a real PostgreSQL: TEST_DATABASE_URL, whose user can create databases.

use expenses::{Desk, Migrator, app};
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_security::{Auth, AuthUser, MemoryStore, SessionConfig, Sessions};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::{HeaderMap, Method, Router};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Test {
    database: TestDatabase,
    db: Database,
    sessions: Sessions,
    client: TestClient,
}

impl Test {
    async fn start() -> Test {
        let database = TestDatabase::create().await;
        let db = database.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        let sessions = Sessions::new(MemoryStore::default(), &SessionConfig::new("http://localhost")).unwrap();
        let desk = Desk::new(db.clone(), Auth::new().with_sessions(sessions.clone()), "http://localhost/");
        let client = TestClient::new(app(desk, Router::new()));
        Test { database, db, sessions, client }
    }

    /// Somebody who has signed in, with this name on the pages.
    async fn person(&self, name: &str) -> User<'_> {
        let sql = "INSERT INTO people (issuer, subject, name) VALUES ('test', $1, $1) RETURNING id";
        let id = sqlx::query_scalar(sql).bind(name).fetch_one(&self.db).await.unwrap();
        let user = AuthUser::new("test", name, Vec::new());
        let cookie = self.sessions.begin(&Method::POST, &HeaderMap::new(), user).await.unwrap();
        let cookie = cookie.to_str().unwrap().split(';').next().unwrap().to_string();
        User { id, cookie, client: &self.client }
    }

    async fn stop(self) {
        drop(self.client);
        self.db.close().await;
        self.database.remove().await;
    }
}

struct User<'a> {
    id: i64,
    cookie: String,
    client: &'a TestClient,
}

impl User<'_> {
    async fn get(&self, path: &str) -> TestResponse {
        self.client.get(path).header("Cookie", &self.cookie).send().await
    }

    async fn post(&self, path: &str, form: &str) -> TestResponse {
        let request = self.client.post(path).header("Cookie", &self.cookie);
        request.header("Content-Type", "application/x-www-form-urlencoded").body(form).send().await
    }

    /// Makes a group and says its path.
    async fn group(&self, name: &str, currency: &str) -> String {
        let made = self.post("/groups", &format!("name={name}&currency={currency}")).await;
        assert_eq!(made.status(), 303, "{}", made.text());
        made.header("location").to_string()
    }

    /// The path of the invitation that the page of a group shows.
    async fn invitation(&self, group: &str) -> String {
        let page = self.get(group).await.text().to_string();
        let (_, rest) = page.split_once("http://localhost/join/").unwrap();
        format!("/join/{}", rest.split('"').next().unwrap())
    }

    async fn spend(&self, group: &str, form: &str, amount: &str, parts: &[(&User<'_>, u32)]) -> TestResponse {
        let parts: String = parts.iter().map(|(it, parts)| format!("&parts_{}={parts}", it.id)).collect();
        let text = format!("form={form}&title=Tea&amount={amount}&paid_by={}&paid_on=2026-12-01{parts}", self.id);
        self.post(&format!("{group}/expenses"), &text).await
    }

    async fn pay(&self, group: &str, from: &User<'_>, to: &User<'_>, amount: i64) -> u16 {
        let form = format!("from={}&to={}&amount={amount}", from.id, to.id);
        self.post(&format!("{group}/payments"), &form).await.status().as_u16()
    }

    /// The balances on the page of a group, in the order of the members.
    async fn balances(&self, group: &str) -> Vec<String> {
        let page = self.get(group).await.text().to_string();
        let part = page.split_once("<h2>Balances</h2>").unwrap().1.split_once("</section>").unwrap().0.to_string();
        let shown = part.split("<span class=\"").skip(1).map(|it| it.split_once('>').unwrap().1);
        shown.map(|it| it.split_once('<').unwrap().0.to_string()).collect()
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-recipes.sh"]
async fn from_the_first_tea_until_all_are_even() {
    let test = Test::start().await;
    let (ada, bob, eve) = (test.person("Ada").await, test.person("Bob").await, test.person("Eve").await);
    let group = ada.group("Rome", "EUR").await;
    let invitation = ada.invitation(&group).await;
    for friend in [&bob, &eve] {
        assert!(friend.get(&invitation).await.text().contains("Rome"));
        // Twice, as after an impatient tap.
        for _ in 0..2 {
            assert_eq!(friend.post(&invitation, "").await.header("location"), group);
        }
    }

    // 10.00 for three: somebody gets the cent. The same form again is not another tea.
    for _ in 0..2 {
        assert_eq!(ada.spend(&group, "a", "10", &[(&ada, 1), (&bob, 1), (&eve, 1)]).await.status(), 303);
    }
    assert_eq!(bob.balances(&group).await, ["6.66 EUR", "-3.33 EUR", "-3.33 EUR"]);
    // Bob pays for himself and, twice, for Eve.
    assert_eq!(bob.spend(&group, "b", "9,00", &[(&ada, 0), (&bob, 1), (&eve, 2)]).await.status(), 303);
    assert_eq!(bob.balances(&group).await, ["6.66 EUR", "2.67 EUR", "-9.33 EUR"]);
    let home = eve.get("/").await;
    assert!(home.text().contains("you owe 9.33 EUR"), "{}", home.text());

    // Only the two of a payment, and only what is owed.
    assert_eq!(bob.pay(&group, &eve, &ada, 666).await, 403);
    assert_eq!(eve.pay(&group, &eve, &ada, 665).await, 409);
    assert_eq!(ada.pay(&group, &ada, &eve, 666).await, 409);
    assert_eq!(eve.pay(&group, &eve, &ada, 666).await, 303);
    assert_eq!(bob.pay(&group, &eve, &bob, 267).await, 303);
    assert_eq!(ada.balances(&group).await, ["0.00 EUR", "0.00 EUR", "0.00 EUR"]);
    assert!(ada.get(&group).await.text().contains("All are even."));

    // What is deleted counts no more, and the page says who did it.
    for _ in 0..2 {
        assert_eq!(eve.post(&format!("{group}/entries/1/delete"), "").await.status(), 303);
    }
    assert_eq!(ada.post(&format!("{group}/entries/1/delete"), "").await.status(), 303);
    assert_eq!(ada.balances(&group).await, ["-6.66 EUR", "3.33 EUR", "3.33 EUR"]);
    assert!(ada.get(&group).await.text().contains("deleted by Eve"));
    assert_eq!(ada.post(&format!("{group}/entries/77/delete"), "").await.status(), 404);
    test.stop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-recipes.sh"]
async fn who_is_not_in_the_group() {
    let test = Test::start().await;
    let (ada, eve) = (test.person("Ada").await, test.person("Eve").await);
    let group = ada.group("Rome", "EUR").await;
    assert_eq!(ada.spend(&group, "a", "10", &[(&ada, 1)]).await.status(), 303);
    let own = eve.group("Oslo", "EUR").await;

    for path in [group.clone(), format!("{group}/expenses"), format!("{group}/events"), "/groups/99".into()] {
        assert_eq!(eve.get(&path).await.status(), 404, "{path}");
        let nobody = test.client.get(&path).send().await;
        assert_eq!((nobody.status().as_u16(), nobody.header("location")), (303, &*format!("/login?return_to={path}")));
    }
    let form = "form=x&title=Tea&amount=1&paid_by=1&paid_on=2026-12-01&parts_1=1";
    let payment = format!("from={}&to={}&amount=1", eve.id, ada.id);
    for (path, form) in [
        (format!("{group}/expenses"), form),
        (format!("{group}/payments"), &payment),
        (format!("{group}/entries/1/delete"), ""),
        // The entry of another group, by way of her own.
        (format!("{own}/entries/1/delete"), ""),
        (format!("{group}/invitation"), ""),
        ("/join/nothing".into(), ""),
    ] {
        assert_eq!(eve.post(&path, form).await.status(), 404, "{path}");
        assert_eq!(test.client.post(&path).body(form).send().await.status(), 401, "{path}");
    }
    // Ada is not in Eve's group, so she cannot have paid there, and has no part in it either.
    let foreign = format!("form=x&title=Tea&amount=1&paid_by={}&paid_on=2026-12-01&parts_{}=1", ada.id, ada.id);
    assert_eq!(eve.post(&format!("{own}/expenses"), &foreign).await.status(), 422);
    assert_eq!(ada.balances(&group).await, ["0.00 EUR"]);

    // A page of another site has the cookie, and nothing else.
    let forged = test.client.post(&format!("{group}/entries/1/delete")).header("Cookie", &ada.cookie);
    assert_eq!(forged.header("Sec-Fetch-Site", "cross-site").send().await.status(), 403);
    assert!(!ada.get(&group).await.text().contains("deleted by"));

    // An old link does nothing: neither one that was replaced, nor one that has ended.
    let old = ada.invitation(&group).await;
    assert_eq!(ada.post(&format!("{group}/invitation"), "").await.status(), 303);
    let new = ada.invitation(&group).await;
    assert_ne!(old, new);
    assert_eq!((eve.get(&old).await.status().as_u16(), eve.post(&old, "").await.status().as_u16()), (404, 404));
    sqlx::query("UPDATE groups SET invitation_ends = now()").execute(&test.db).await.unwrap();
    assert_eq!((eve.get(&new).await.status().as_u16(), eve.post(&new, "").await.status().as_u16()), (404, 404));
    assert!(ada.get(&group).await.text().contains("The last link has ended."));
    test.stop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-recipes.sh"]
async fn a_form_that_is_not_right() {
    let test = Test::start().await;
    let ada = test.person("<b>Ada</b>").await;
    let group = ada.group("%3Cscript%3Ehello%3C%2Fscript%3E", "TND").await;
    let send = async |form: &str| ada.post(&format!("{group}/expenses"), form).await;
    let id = ada.id;
    let good = format!("form=a&title=Tea&amount=1.5&paid_by={id}&paid_on=2026-12-01&parts_{id}=1");
    for (from, to, message) in [
        ("title=Tea", "title=+", "Say what it was for."),
        ("amount=1.5", "amount=1.2345", "Write an amount"),
        ("amount=1.5", "amount=-1", "Write an amount"),
        ("paid_on=2026-12-01", "paid_on=2999-01-01", "Choose a day"),
        ("paid_on=2026-12-01", "paid_on=2026-02-30", "Choose a day"),
        ("paid_by=", "paid_by=7", "Choose who paid."),
        ("parts_1=1", "parts_1=0", "Give somebody a part"),
        ("parts_1=1", "parts_1=101", "Give somebody a part"),
        ("parts_1=1", "parts_1=-1", "Give somebody a part"),
    ] {
        let page = send(&good.replace(from, to)).await;
        assert_eq!(page.status(), 422, "{to}");
        assert!(page.text().contains(message), "{to}: {}", page.text());
        // What was right is still there.
        assert!(page.text().contains(r#"name="form" value="a""#));
    }
    assert_eq!(send(&good.replace("form=a&", "")).await.status(), 400);
    assert_eq!(send(&good.replace("title=Tea", "title=%3Ci%3ETea")).await.status(), 303);
    let page = ada.get(&group).await;
    for text in ["<script>", "<b>", "<i>"] {
        assert!(!page.text().contains(text), "{}", page.text());
    }
    assert!(page.text().contains("1.500 TND"));
    assert_eq!(ada.post("/groups", "name=+&currency=EUR").await.status(), 422);
    assert_eq!(ada.post("/groups", "name=Rome&currency=XXX").await.status(), 400);
    let missing = ada.get("/nothing").await;
    assert!(missing.status() == 404 && missing.header("content-type").starts_with("text/html"));
    test.stop().await;
}

/// The balances are those of the last commit, whoever comes at the same time.
#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-recipes.sh"]
async fn at_the_same_time() {
    let test = Test::start().await;
    let (ada, bob) = (test.person("Ada").await, test.person("Bob").await);
    let group = ada.group("Rome", "JPY").await;
    let link = ada.invitation(&group).await;
    let (one, two) = tokio::join!(bob.post(&link, ""), bob.post(&link, ""));
    assert_eq!((one.status().as_u16(), two.status().as_u16()), (303, 303));
    let both = [(&ada, 1), (&bob, 1)];
    let (one, two) = tokio::join!(ada.spend(&group, "a", "100", &both), ada.spend(&group, "a", "100", &both));
    assert_eq!((one.status().as_u16(), two.status().as_u16()), (303, 303));
    assert_eq!(ada.balances(&group).await, ["50 JPY", "-50 JPY"]);
    // Both say that Bob has paid. It counts once.
    let (one, two) = tokio::join!(ada.pay(&group, &bob, &ada, 50), bob.pay(&group, &bob, &ada, 50));
    assert_eq!([one.min(two), one.max(two)], [303, 409]);
    assert_eq!(ada.balances(&group).await, ["0 JPY", "0 JPY"]);

    let spend = async |i: u32| ada.spend(&group, &format!("f{i}"), "3", &both).await.status().as_u16();
    let all = tokio::join!(spend(0), spend(1), spend(2), spend(3), spend(4), spend(5), spend(6), spend(7));
    assert_eq!(all, (303, 303, 303, 303, 303, 303, 303, 303));
    // Eight times 3 for two: the odd one goes to each in turn.
    assert_eq!(ada.balances(&group).await, ["12 JPY", "-12 JPY"]);
    let sql = "SELECT count(*) FROM entries e WHERE amount <> (SELECT sum(amount) FROM shares s WHERE s.entry = e.id)";
    assert_eq!(sqlx::query_scalar::<_, i64>(sql).fetch_one(&test.db).await.unwrap(), 0);
    test.stop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-recipes.sh"]
async fn an_open_page_hears_of_a_change() {
    let test = Test::start().await;
    let ada = test.person("Ada").await;
    let group = ada.group("Rome", "EUR").await;
    let page = ada.get(&group).await.text().to_string();
    let path = page.split_once("data-events=\"").unwrap().1.split('"').next().unwrap().to_string();
    // Before the page has asked for its events.
    ada.spend(&group, "a", "1", &[(&ada, 1)]).await;
    let mut io = test.client.connect();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {}\r\n\r\n", ada.cookie);
    io.write_all(request.as_bytes()).await.unwrap();
    let mut all = String::new();
    while !all.contains("event: changed") {
        let mut part = [0; 1000];
        let count = tokio::time::timeout(Duration::from_secs(5), io.read(&mut part)).await.expect(&all).unwrap();
        assert!(count > 0, "{all}");
        all += std::str::from_utf8(&part[..count]).unwrap();
    }
    assert!(!all.contains("Tea"), "only that something has changed: {all}");
    drop(io);
    test.stop().await;
}
