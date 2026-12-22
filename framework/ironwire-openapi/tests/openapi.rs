//! The document against the routes that it is about, and against OpenAPI's own schema.

use ironwire_openapi::{Api, Document, Info, delete, get, post};
use ironwire_test::TestClient;
use ironwire_web::{AppError, Invalid, Json, Path, Query, Router, StatusCode, Valid, Validate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
struct Item {
    /// Never changes.
    #[serde(default)]
    id: i64,
    #[schemars(length(min = 1, max = 5))]
    name: String,
    note: Option<String>,
    kind: Kind,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Cup,
    Plate,
}

/// The same for both sides, but not what is in it.
#[derive(Serialize, Deserialize, JsonSchema)]
struct Order {
    items: Vec<Item>,
}

impl Validate for Item {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check((1..=5).contains(&self.name.chars().count()), "name", "must have 1 to 5 characters");
    }
}

#[derive(Deserialize, JsonSchema)]
struct Page {
    /// The last ID of the page before.
    after: i64,
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct Place {
    shelf: String,
    row: u8,
}

fn cup(id: i64) -> Item {
    Item { id, name: "Cup".to_string(), note: None, kind: Kind::Cup }
}

async fn list(Query(page): Query<Page>) -> Json<Vec<Item>> {
    let limit = page.limit.unwrap_or(3).min(10);
    Json((0..limit.into()).map(|it| cup(page.after + it)).collect())
}

async fn create(Valid(Json(item)): Valid<Json<Item>>) -> (StatusCode, [(&'static str, String); 1], Json<Item>) {
    (StatusCode::CREATED, [("location", format!("/items/{}", item.id))], Json(item))
}

async fn show(Path(id): Path<i64>) -> Result<Json<Item>, AppError> {
    if id == 0 { Err(AppError::not_found()) } else { Ok(Json(cup(id))) }
}

async fn remove(Path(id): Path<i64>) -> StatusCode {
    if id == 7 { StatusCode::ACCEPTED } else { StatusCode::NO_CONTENT }
}

async fn order(Json(order): Json<Order>) -> Json<Order> {
    Json(order)
}

async fn place(Path(place): Path<Place>) -> String {
    format!("{} {}", place.shelf, place.row)
}

fn api() -> (Router, Document) {
    let items =
        Api::new().route("/", get(list).summary("Items").tag("items").post(create).status(StatusCode::CREATED)).route(
            "/:id",
            get(show)
                .error(StatusCode::NOT_FOUND, "There is no such item.")
                .delete(remove)
                .status(StatusCode::NO_CONTENT),
        );
    Api::new()
        .nest("/items", items)
        .route("/orders", post(order).secured("key", &[]))
        .route("/places/:row/:shelf", get(place).description("Where <b>it</b> is & \"more\""))
        .with(|it| it.route("/secret", ironwire_web::get(async || "hidden")))
        .build(
            Info::new("Shop </title><script>alert(1)</script>", "1.0")
                .server("https://api.example.com")
                .security("key", json!({ "type": "apiKey", "in": "header", "name": "x-key" })),
        )
}

fn client() -> (TestClient, Document) {
    let (router, document) = api();
    let router = router.merge(document.json_route("/openapi.json")).merge(document.page_route("/docs"));
    (TestClient::new(router.with_state(())), document)
}

/// Whether `value` fits the schema at this place of the document.
fn fits(document: &Value, place: &str, value: &Value) -> bool {
    let mut whole = document.clone();
    whole["$ref"] = format!("#{place}").into();
    assert!(document.pointer(&place.replace("%7B", "{").replace("%7D", "}")).is_some(), "there is no {place}");
    jsonschema::draft202012::new(&whole).unwrap().is_valid(value)
}

#[test]
fn it_is_openapi() {
    let schema: Value = serde_json::from_str(include_str!("oas-3.1.json")).unwrap();
    let schema = jsonschema::draft202012::new(&schema).unwrap();
    let (_, document) = api();
    let errors: Vec<String> =
        schema.iter_errors(document.json()).map(|it| format!("{} {it}", it.instance_path())).collect();
    assert!(errors.is_empty(), "{errors:#?}");
    // It sees what is wrong.
    let mut wrong = document.json().clone();
    wrong["paths"]["/items/{id}"]["get"]["parameters"][0]["required"] = false.into();
    assert!(!schema.is_valid(&wrong));
    // Each reference leads somewhere.
    fn check(all: &Value, it: &Value, count: &mut u32) {
        match it {
            Value::Object(fields) => {
                if let Some(to) = fields.get("$ref").and_then(Value::as_str) {
                    assert!(all.pointer(to.strip_prefix('#').unwrap()).is_some(), "{to} is missing");
                    *count += 1;
                }
                fields.values().for_each(|it| check(all, it, count));
            }
            Value::Array(items) => items.iter().for_each(|it| check(all, it, count)),
            _ => {}
        }
    }
    let mut count = 0;
    check(document.json(), document.json(), &mut count);
    assert!(count > 20, "{count}");
}

#[test]
fn it_has_the_routes() {
    let (_, document) = api();
    let all = document.json();
    let paths = all["paths"].as_object().unwrap();
    let mut found: Vec<String> = Vec::new();
    for (path, methods) in paths {
        for (method, it) in methods.as_object().unwrap() {
            found.push(format!("{method} {path} {}", it["operationId"].as_str().unwrap()));
        }
    }
    let expected = [
        "delete /items/{id} deleteItemsById",
        "get /items getItems",
        "get /items/{id} getItemsById",
        "get /places/{row}/{shelf} getPlacesByRowByShelf",
        "post /items postItems",
        "post /orders postOrders",
    ];
    found.sort();
    assert_eq!(found, expected);

    let list = &paths["/items"]["get"];
    assert_eq!((&list["summary"], &list["tags"]), (&json!("Items"), &json!(["items"])));
    let parameters = list["parameters"].as_array().unwrap();
    let after = parameters.iter().find(|it| it["name"] == "after").unwrap();
    assert_eq!((&after["in"], &after["required"]), (&json!("query"), &json!(true)));
    assert_eq!(after["description"], "The last ID of the page before.");
    let limit = parameters.iter().find(|it| it["name"] == "limit").unwrap();
    assert_eq!((&limit["required"], &limit["schema"]["type"]), (&json!(false), &json!("integer")));

    // The parameters of a struct by their names, whatever its order.
    let place = &paths["/places/{row}/{shelf}"]["get"]["parameters"];
    assert_eq!((&place[0]["name"], &place[0]["schema"]["type"]), (&json!("row"), &json!("integer")));
    assert_eq!((&place[1]["name"], &place[1]["schema"]["type"]), (&json!("shelf"), &json!("string")));

    let statuses = |path: &str, method: &str| -> Vec<String> {
        paths[path][method]["responses"].as_object().unwrap().keys().cloned().collect()
    };
    let sorted = |mut it: Vec<String>| {
        it.sort();
        it
    };
    assert_eq!(sorted(statuses("/items", "post")), ["201", "400", "413", "415", "422", "default"]);
    assert_eq!(sorted(statuses("/items/{id}", "get")), ["200", "400", "404", "default"]);
    assert_eq!(sorted(statuses("/items/{id}", "delete")), ["204", "400", "default"]);
    assert_eq!(paths["/orders"]["post"]["security"], json!([{ "key": [] }]));
    assert_eq!(paths["/items/{id}"]["delete"]["responses"]["204"].get("content"), None);
}

#[tokio::test]
async fn it_is_true() {
    let (client, document) = client();
    let all = document.json();
    let answer = |path: &str, method: &str, status: u16| {
        let path = path.replace('/', "~1").replace('{', "%7B").replace('}', "%7D");
        let kind = if status < 400 { "application~1json" } else { "application~1problem+json" };
        format!("/paths/{path}/{method}/responses/{status}/content/{kind}/schema")
    };

    let list: Value = client.get("/items?after=3").send().await.json();
    assert!(fits(all, &answer("/items", "get", 200), &list), "{list}");
    assert!(!fits(all, &answer("/items", "get", 200), &json!([{ "id": 1 }])));
    // `id` is always there.
    assert!(!fits(all, &answer("/items", "get", 200), &json!([{ "name": "Cup", "note": null, "kind": "cup" }])));
    let one: Value = client.get("/items/5").send().await.json();
    assert!(fits(all, &answer("/items/{id}", "get", 200), &one), "{one}");

    // What the document takes, the route takes, and the other way round.
    let good = json!({ "name": "Cup", "kind": "cup" });
    let with = |name: &str, value: Value| {
        let mut it = good.clone();
        it[name] = value;
        it
    };
    let body = "/paths/~1items/post/requestBody/content/application~1json/schema";
    for (item, is_good) in [
        (good.clone(), true),
        (with("id", 4.into()), true),
        (with("note", Value::Null), true),
        (with("name", "".into()), false),
        (with("name", "too long".into()), false),
        (with("name", Value::Null), false),
        (with("kind", "Cup".into()), false),
        (with("id", "4".into()), false),
        (json!({ "name": "Cup" }), false),
        (json!([]), false),
    ] {
        let response = client.post("/items").json(&item).send().await;
        assert_eq!(fits(all, body, &item), is_good, "{item}");
        assert_eq!(response.status() == 201, is_good, "{item}");
        let place = answer("/items", "post", if is_good { 201 } else { 422 });
        assert!(fits(all, &place, &response.json()), "{item}");
    }

    let missing = client.get("/items/0").send().await;
    assert_eq!(missing.status(), 404);
    assert!(fits(all, &answer("/items/{id}", "get", 404), &missing.json()));
    assert_eq!(client.get("/places/3/top").send().await.text(), "top 3");
    assert_eq!(client.delete("/items/1").send().await.status(), 204);
    assert!(document.mismatches().is_empty());

    // An answer that nobody told the document about, once.
    for _ in 0..2 {
        assert_eq!(client.delete("/items/7").send().await.status(), 202);
    }
    assert_eq!(document.mismatches(), ["DELETE /items/:id answered 202, which is not in its document"]);
}

/// `id` can be left out by a client, and is always there in an answer.
#[test]
fn both_sides_of_a_type() {
    let (_, document) = api();
    let schemas = &document.json()["components"]["schemas"];
    let required = |name: &str| schemas[name]["required"].to_string();
    assert!(!required("Item").contains("id") && required("ItemOutput").contains("id"), "{schemas:#}");
    let items = |name: &str| &schemas[name]["properties"]["items"]["items"]["$ref"];
    assert_eq!(items("Order"), "#/components/schemas/Item");
    assert_eq!(items("OrderOutput"), "#/components/schemas/ItemOutput");
    // The same for both, so there once.
    assert!(schemas.get("Kind").is_some() && schemas.get("KindOutput").is_none());
}

#[tokio::test]
async fn it_is_served() {
    let (client, document) = client();
    let response = client.get("/openapi.json").send().await;
    assert_eq!(response.header("content-type"), "application/json");
    let served: Value = response.json();
    assert_eq!(&served, document.json());
    assert!(!served.to_string().contains("secret"));

    let response = client.get("/docs").send().await;
    let policy = response.header("content-security-policy");
    assert!(policy.contains("default-src 'none'") && !policy.contains("script-src"), "{policy}");
    let page = response.text();
    assert!(!page.contains("<script") && !page.contains("<b>it</b>"), "{page}");
    assert!(page.contains("Where &lt;b&gt;it&lt;/b&gt; is &amp; &quot;more&quot;"), "{page}");
    assert!(page.contains("/places/{row}/{shelf}"));

    // Nobody asked for it.
    let (router, _) = api();
    assert_eq!(TestClient::new(router.with_state(())).get("/openapi.json").send().await.status(), 404);
}

#[test]
fn what_would_be_wrong() {
    let refused = |api: fn() -> Api| {
        let error =
            catch_unwind(AssertUnwindSafe(|| api().build(Info::new("Shop", "1")))).err().expect("it is refused");
        error.downcast_ref::<String>().cloned().unwrap_or_default()
    };
    let none = refused(|| Api::new().route("/items/:id", delete(remove)));
    assert!(none.contains("DELETE /items/:id") && none.contains("say which"), "{none}");
    let always = refused(|| Api::new().route("/items/:id", get(show).status(StatusCode::CREATED)));
    assert!(always.contains("cannot choose"), "{always}");
    let names = refused(|| Api::new().route("/places/:shelf/:column", get(place)));
    assert!(names.contains("are not its parameters"), "{names}");
    let fewer = refused(|| Api::new().route("/places/:shelf", get(place)));
    assert!(fewer.contains("are not its parameters"), "{fewer}");
    let more = refused(|| Api::new().route("/places/:shelf/:row/:side", get(place)));
    assert!(more.contains("are not its parameters"), "{more}");
    let count = refused(|| Api::new().route("/items/:id/:other", get(show)));
    assert!(count.contains("another number"), "{count}");
    let two = refused(|| Api::new().route("/items/:id", get(show)).route("/items/:name", post(order)));
    assert!(two.contains("same path"), "{two}");
}

#[test]
fn other_types() {
    async fn all(
        _: Query<BTreeMap<String, String>>,
        _: Path<(i64, String)>,
        body: String,
    ) -> Result<Vec<u8>, AppError> {
        Ok(body.into())
    }
    let (_, document) = Api::<()>::new()
        .route("/a/:b/:c", post(all))
        .route("/d/:e", get(async || ()))
        .build(Info::new("Shop", "1").errors("text/plain", json!({ "type": "string" })));
    let all = &document.json()["paths"]["/a/{b}/{c}"]["post"];
    let kinds: Vec<&Value> = all["parameters"].as_array().unwrap().iter().map(|it| &it["schema"]["type"]).collect();
    assert_eq!(kinds, [&json!("object"), &json!("integer"), &json!("string")]);
    assert_eq!(all["requestBody"]["content"]["text/plain"]["schema"]["type"], "string");
    assert_eq!(all["responses"]["400"]["content"]["text/plain"]["schema"]["type"], "string");
    assert!(document.json()["components"]["schemas"].as_object().unwrap().is_empty());
    // One that the handler does not read is there all the same.
    assert_eq!(document.json()["paths"]["/d/{e}"]["get"]["parameters"][0]["name"], "e");
}

#[cfg(feature = "security")]
#[test]
fn who_is_signed_in() {
    use ironwire_security::{Auth, AuthUser};
    let api = Api::<Auth>::new().route("/me", get(async |user: AuthUser| user.subject().to_string()));
    let (_, document) = api.build(Info::new("Shop", "1"));
    let me = &document.json()["paths"]["/me"]["get"];
    assert_eq!(me["security"], json!([{ "user": [] }]));
    assert!(me["responses"].get("401").is_some());
    let scheme = &document.json()["components"]["securitySchemes"]["user"];
    assert_eq!(scheme, &json!({ "type": "http", "scheme": "bearer" }));
}
