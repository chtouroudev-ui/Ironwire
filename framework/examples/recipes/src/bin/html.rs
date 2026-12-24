//! HTML pages from templates, and a form.
//!
//! Needs: ironwire-web, ironwire-html, serde, tokio; for the tests ironwire-test.

use ironwire_html::{Page, SeeOther, Template, askama};
use ironwire_web::{App, AppError, Config, Form, Invalid, InvalidField, Router, Server, State, Valid, Validate, get};
use serde::Deserialize;
use std::sync::{Arc, Mutex};

type Names = Arc<Mutex<Vec<String>>>;

/// Usually `path = "people.html"`, for a file in the folder `templates` beside `src`.
/// What is printed is escaped. Scripts and styles have to be files of this site.
#[derive(Template)]
#[template(
    askama = askama,
    ext = "html",
    source = r#"<!doctype html>
<title>People</title>
<ul>{% for name in names %}<li>{{ name }}</li>{% endfor %}</ul>
<form method="post">
  <input name="name">
  {% for error in errors %}<p>{{ error.field }} {{ error.message }}</p>{% endfor %}
  <button>Add</button>
</form>"#
)]
struct People {
    names: Vec<String>,
    errors: Vec<InvalidField>,
}

#[derive(Deserialize)]
struct New {
    #[serde(default)]
    name: String,
}

impl Validate for New {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(!self.name.trim().is_empty(), "name", "must not be empty");
    }
}

async fn people(State(names): State<Names>) -> Page<People> {
    Page(People { names: names.lock().unwrap().clone(), errors: Vec::new() })
}

/// `Result` as an argument: the handler runs though the form is wrong, and shows it again.
async fn add(State(names): State<Names>, new: Result<Valid<Form<New>>, AppError>) -> Result<SeeOther, Page<People>> {
    let mut names = names.lock().unwrap();
    match new {
        Ok(Valid(Form(new))) => {
            names.push(new.name);
            // Then nobody sends it again by accident.
            Ok(SeeOther::to("/").expect("a path of this site"))
        }
        Err(error) => Err(Page(People { names: names.clone(), errors: error.fields().to_vec() })),
    }
}

fn app() -> App {
    Router::new().route("/", get(people).post(add)).with_state(Names::default())
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app(), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;

    #[tokio::test]
    async fn text_stays_text() {
        let client = TestClient::new(app());
        let send = async |form: &str| {
            client.post("/").header("Content-Type", "application/x-www-form-urlencoded").body(form).send().await
        };
        let added = send("name=%3Cb%3EAda").await;
        assert_eq!((added.status().as_u16(), added.header("location")), (303, "/"));
        assert!(send("name=").await.text().contains("name must not be empty"));
        let page = client.get("/").send().await;
        assert!(!page.text().contains("<b>") && page.text().contains("Ada"), "{}", page.text());
    }
}
