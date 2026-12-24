//! Full text search with OpenSearch or Elasticsearch.
//!
//! Needs: ironwire-web, ironwire-search, serde, serde_json, tokio; for the tests ironwire-test.
//! Settings: SEARCH_URL, SEARCH_USER, SEARCH_PASSWORD, SEARCH_CA_FILE.

use ironwire_search::{Document, Index, Page, Query as Words, Search, SearchConfig};
use ironwire_web::{App, AppError, BoxError, Config, Json, Path, Query, Router, Server, State, StatusCode, get, put};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Serialize, Deserialize)]
struct Article {
    id: i64,
    title: String,
    text: String,
}

impl Document for Article {
    const INDEX: &'static str = "recipes-articles";

    fn id(&self) -> String {
        self.id.to_string()
    }
}

const ARTICLES: Index<Article> = Index::new();

/// Makes the index if it is not there. A document with another field is refused.
async fn prepare(search: &Search) -> Result<(), BoxError> {
    let fields = json!({ "id": { "type": "long" }, "title": { "type": "text" }, "text": { "type": "text" } });
    ARTICLES.create(search, fields).await?;
    Ok(())
}

/// Keep the articles in a database too: an index is only a copy to look things up in.
async fn save(State(search): State<Search>, Path(id): Path<i64>, Json(mut it): Json<Article>) -> Result<StatusCode, AppError> {
    it.id = id;
    ARTICLES.save(&search, &it).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Asked {
    words: String,
}

/// What somebody typed is only words. One in the title counts three times.
async fn find(State(search): State<Search>, Query(it): Query<Asked>) -> Result<Json<Vec<Article>>, AppError> {
    let words = Words::words(&["title^3", "text"], &it.words);
    Ok(Json(ARTICLES.find(&search, words, Page::of(20)).await?.items))
}

fn app(search: Search) -> App {
    Router::new().route("/articles", get(find)).route("/articles/:id", put(save)).with_state(search)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let search = Search::new(&SearchConfig::from_env()?)?;
    prepare(&search).await?;
    Server::new(app(search), Config::from_env()?).run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::Value;
    use std::time::Duration;

    #[tokio::test]
    #[ignore = "needs OpenSearch: scripts/search.sh start"]
    async fn the_title_counts_more() {
        let variable = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let config = SearchConfig {
            login: Some((variable("TEST_SEARCH_USER"), variable("TEST_SEARCH_PASSWORD"))),
            ca_file: Some(variable("TEST_SEARCH_CA").into()),
            timeout: Duration::from_secs(60),
            ..SearchConfig::new("https://localhost:55450")
        };
        let search = Search::new(&config).unwrap();
        ARTICLES.remove(&search).await.unwrap();
        prepare(&search).await.unwrap();
        let client = TestClient::new(app(search.clone()));
        for (id, title, text) in [(1, "Cooking", "With a whale of a pan."), (2, "The whale", "It is large.")] {
            let article = json!({ "id": 0, "title": title, "text": text });
            assert_eq!(client.put(&format!("/articles/{id}")).json(&article).send().await.status(), 204);
        }
        // The server shows new documents after a second. Only tests cannot wait for that.
        ARTICLES.refresh(&search).await.unwrap();
        let found = client.get("/articles?words=whale").send().await.json::<Vec<Value>>();
        assert_eq!(found.iter().map(|it| it["id"].as_i64().unwrap()).collect::<Vec<_>>(), [2, 1]);
        ARTICLES.remove(&search).await.unwrap();
    }
}
