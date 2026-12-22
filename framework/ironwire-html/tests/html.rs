//! What a browser gets, over HTTP.

use ironwire_html::{POLICY, Page, SeeOther, Template, askama};
use ironwire_test::TestClient;
use ironwire_web::{AppError, Form, Invalid, Router, SafeHeaders, StatusCode, Valid, Validate, get, header, post};
use std::fmt;

#[derive(Template)]
#[template(askama = askama, path = "people.html")]
struct People {
    title: String,
    names: Vec<String>,
}

fn people(title: &str, names: &[&str]) -> Page<People> {
    Page(People { title: title.to_string(), names: names.iter().map(|it| it.to_string()).collect() })
}

async fn get_page<R: ironwire_web::IntoResponse + Send + 'static>(page: fn() -> R) -> ironwire_test::TestResponse {
    let app = Router::new().route("/", get(move || std::future::ready(page()))).layer(SafeHeaders).with_state(());
    TestClient::new(app).get("/").send().await
}

const EVIL: &str = "\"'><script>alert(1)</script>&amp;";

#[tokio::test]
async fn text_stays_text() {
    let response = get_page(|| people(EVIL, &[EVIL, "é日"])).await;
    assert_eq!((response.status().as_u16(), response.header("content-type")), (200, "text/html; charset=utf-8"));
    let text = response.text();
    assert!(!text.contains("<script") && !text.contains(EVIL) && !text.contains("\"'"), "{text}");
    let escaped = "&#34;&#39;&#62;&#60;script&#62;alert(1)&#60;/script&#62;&#38;amp;";
    // The title, two attributes, the text and the item.
    assert_eq!(text.matches(escaped).count(), 5, "{text}");
    assert!(text.contains("<li>é日</li>") && text.contains("name=%22%27%3E%3Cscript%3E"), "{text}");
    assert!(get_page(|| people("a", &[])).await.text().contains("<p>Nobody.</p>"));
}

/// No escaping helps against a link to `javascript:`. The policy does.
#[tokio::test]
async fn no_script_of_a_user() {
    let response = get_page(|| people("a", &[])).await;
    let policy = response.header("content-security-policy");
    assert_eq!(policy, POLICY);
    let rules: Vec<&str> = policy.split(';').map(str::trim).collect();
    for rule in ["default-src 'self'", "object-src 'none'", "base-uri 'none'", "form-action 'self'"] {
        assert!(rules.contains(&rule), "{rule}");
    }
    assert!(!policy.contains("unsafe") && !policy.contains("script-src") && policy.contains("frame-ancestors 'none'"));
    assert_eq!(response.header("x-content-type-options"), "nosniff");
    // A page can ask for something else.
    let own = get_page(|| ([(header::CONTENT_SECURITY_POLICY, "default-src 'none'")], people("a", &[]))).await;
    assert_eq!(own.header("content-security-policy"), "default-src 'none'");
    let missing = get_page(|| (StatusCode::NOT_FOUND, people("a", &[]))).await;
    assert_eq!((missing.status().as_u16(), missing.header("content-security-policy")), (404, POLICY));
}

/// Nothing of it leaves, also not the reason.
#[tokio::test]
async fn a_page_that_fails() {
    struct Broken;
    impl fmt::Display for Broken {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            Err(fmt::Error)
        }
    }
    #[derive(Template)]
    #[template(askama = askama, source = "<p>first</p>{{ broken }}", ext = "html")]
    struct Half {
        broken: Broken,
    }
    let response = get_page(|| Page(Half { broken: Broken })).await;
    assert_eq!(response.status(), 500);
    assert!(!response.text().contains("first"), "{}", response.text());
}

#[tokio::test]
async fn only_pages_of_this_site() {
    for path in ["/", "/a/b?c=d%20e#f", "/?to=//other.example"] {
        let there = SeeOther::to(path).unwrap();
        let app = Router::new().route("/", post(move || std::future::ready(there.clone()))).with_state(());
        let response = TestClient::new(app).post("/").send().await;
        assert_eq!((response.status().as_u16(), response.header("location")), (303, path));
    }
    for path in [
        "",
        "a",
        "//other.example",
        "/\\other.example",
        "\\/other.example",
        "/\t/other.example",
        "/\n/other.example",
        "https://other.example",
        "javascript:alert(1)",
        " //other.example",
        "/a b",
        "/é",
    ] {
        let error = SeeOther::to(path).unwrap_err();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST, "{path:?}");
    }
}

#[derive(serde::Deserialize, Debug)]
struct New {
    name: String,
    age: Option<u8>,
    #[serde(default)]
    is_admin: bool,
}

impl Validate for New {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(!self.name.is_empty(), "name", "must not be empty");
    }
}

/// The page comes back with what is wrong.
#[tokio::test]
async fn forms() {
    async fn add(new: Result<Valid<Form<New>>, AppError>) -> Result<SeeOther, (StatusCode, Page<People>)> {
        match new {
            Ok(Valid(Form(new))) => {
                Ok(SeeOther::to(&format!("/{}/{:?}/{}", new.name.len(), new.age, new.is_admin)).unwrap())
            }
            Err(error) => {
                let names: Vec<String> =
                    error.fields().iter().map(|it| format!("{} {}", it.field, it.message)).collect();
                Err((error.status(), Page(People { title: "New".to_string(), names })))
            }
        }
    }
    let client = TestClient::new(Router::new().route("/", post(add)).with_state(()));
    let kind = "application/x-www-form-urlencoded";
    let send = async |kind: &str, body: &[u8]| client.post("/").header("content-type", kind).body(body).send().await;
    for (body, to) in [
        ("name=ada+l%C3%A9&age=36&is_admin=on", "/7/Some(36)/true"),
        ("name=ada&age=", "/3/None/false"),
        ("name=ada&is_admin=false", "/3/None/false"),
    ] {
        let response = send("Application/X-WWW-Form-Urlencoded; charset=UTF-8", body.as_bytes()).await;
        assert_eq!((response.status().as_u16(), response.header("location")), (303, to), "{body}");
    }
    for (body, status, field) in [
        (&b"name="[..], 422, "name must not be empty"),
        (b"age=3", 422, "name is required"),
        (b"name=a&age=old", 422, "age must be a whole number in range"),
        (b"name=a&name=b", 422, "name is given twice"),
        (b"name=a&is_admin=yes", 422, "is_admin must be true or false"),
        (b"name=%zz", 400, "name is not valid"),
        (b"name=%00", 400, "name is not valid"),
        (b"%zz=a", 400, " a name is not valid"),
        (b"name=\xff", 400, "Nobody"),
    ] {
        let response = send(kind, body).await;
        let text = response.text();
        assert!(response.status() == status && text.contains(field), "{field}: {} {text}", response.status());
    }
    for other in ["", "application/json", "text/plain", "multipart/form-data; boundary=a"] {
        assert_eq!(send(other, b"name=ada").await.status(), 415, "{other}");
    }
}

/// A server has better things to do than to read it for long.
#[tokio::test]
async fn a_long_form() {
    let read = async |Form(fields): Form<std::collections::HashMap<String, String>>| fields.len().to_string();
    let client = TestClient::new(Router::new().route("/", post(read)).with_state(()));
    let send = async |body: String| {
        let request = client.post("/").header("content-type", "application/x-www-form-urlencoded");
        request.body(body).send().await
    };
    let start = std::time::Instant::now();
    assert_eq!(send("a&".repeat(100_000)).await.text(), "1");
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    assert_eq!(send("a".repeat(300 << 10)).await.status(), 413);
}
