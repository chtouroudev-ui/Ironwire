//! The documents of one index.

use crate::{Page, Query, Search, SearchError};
use opensearch::indices::{IndicesCreateParts, IndicesDeleteParts, IndicesRefreshParts};
use opensearch::params::{Refresh, VersionType};
use opensearch::{BulkOperation, BulkOperations, BulkParts, DeleteParts, GetParts, IndexParts, SearchParts};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::marker::PhantomData;

/// A type whose values are the documents of an index.
pub trait Document: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Lower case letters, digits, `-` and `_`.
    const INDEX: &'static str;

    /// The key: another document with it takes the place of this one. Up to 512 bytes, and
    /// not empty.
    fn id(&self) -> String;

    /// A number that goes up with each change, such as a column that counts them. Then an
    /// older state that arrives late never takes the place of a newer one: see
    /// `Index::save`. `None` if there is no such thing.
    fn version(&self) -> Option<i64> {
        None
    }
}

/// What a search found.
#[derive(Clone, Debug)]
pub struct Found<T> {
    /// The documents of the page.
    pub items: Vec<T>,
    /// How many there are on all pages.
    pub total: u64,
}

/// Writes, deletes, reads and finds the documents of the index of `T`.
///
/// `get` sees a change at once. `find` sees it after a moment, by default up to a second;
/// `refresh` is for tests.
pub struct Index<T>(PhantomData<fn() -> T>);

impl<T> Default for Index<T> {
    fn default() -> Self {
        Index::new()
    }
}

impl<T> Index<T> {
    pub const fn new() -> Index<T> {
        Index(PhantomData)
    }
}

/// An empty one is a request for something else: with none, a server makes up its own.
fn key(id: &str) -> Result<&str, SearchError> {
    // `.` and `..` would be parts of a path, and leave it.
    match id {
        "" | "." | ".." => Err(SearchError::Form("a document has no usable id".to_string())),
        _ if id.len() > 512 => Err(SearchError::Form("the id of a document has more than 512 bytes".to_string())),
        _ => Ok(id),
    }
}

fn read<T: DeserializeOwned>(source: Value) -> Result<T, SearchError> {
    // Its text can repeat the document.
    serde_json::from_value(source).map_err(|_| SearchError::Form("a document has another form than its type".into()))
}

impl<T: Document> Index<T> {
    /// Makes the index with these fields, unless it is there, and says whether it did. Call
    /// it at the start of the application.
    ///
    /// ```ignore
    /// ARTICLES.create(&search, json!({
    ///     "id": { "type": "long" },
    ///     "title": { "type": "text" },
    ///     "kind": { "type": "keyword" },
    /// })).await?;
    /// ```
    ///
    /// A document with another field is refused then, and does not add it. An index that is
    /// there stays as it is, also if its fields are others.
    pub async fn create(&self, search: &Search, fields: Value) -> Result<bool, SearchError> {
        let body = json!({ "mappings": { "dynamic": "strict", "properties": fields } });
        let indices = search.client().indices();
        let request = indices.create(IndicesCreateParts::Index(T::INDEX)).body(body);
        match search.ask(request.send(), &[]).await {
            Ok(_) => Ok(true),
            Err(SearchError::Refused { status: 400, name }) if name == "resource_already_exists_exception" => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Deletes the index with all its documents, and says whether there was one.
    pub async fn remove(&self, search: &Search) -> Result<bool, SearchError> {
        let names = [T::INDEX];
        let indices = search.client().indices();
        let request = indices.delete(IndicesDeleteParts::Index(&names));
        let (status, answer) = search.ask(request.send(), &[404]).await?;
        if status == 404 && answer["error"]["type"] != "index_not_found_exception" {
            return Err(SearchError::refused(status, None));
        }
        Ok(status != 404)
    }

    /// Writes a document, in the place of the one with its key if there is one. False if it
    /// has a `version` and the one that is there, or was deleted a moment ago, is newer.
    pub async fn save(&self, search: &Search, value: &T) -> Result<bool, SearchError> {
        self.write(search, value, Refresh::False).await
    }

    /// As `save`, and returns when `find` sees it, by default after up to a second.
    pub async fn save_and_wait(&self, search: &Search, value: &T) -> Result<bool, SearchError> {
        self.write(search, value, Refresh::WaitFor).await
    }

    async fn write(&self, search: &Search, value: &T, refresh: Refresh) -> Result<bool, SearchError> {
        let id = value.id();
        let request = search.client().index(IndexParts::IndexId(T::INDEX, key(&id)?));
        let mut request = request.body(value).refresh(refresh);
        if let Some(version) = value.version() {
            request = request.version(version).version_type(VersionType::ExternalGte);
        }
        let (status, _) = search.ask(request.send(), &[409]).await?;
        Ok(status != 409)
    }

    /// Writes many documents with one request, each as `save` does. If the server does not
    /// take some of them, the others are written all the same, and the error names those. All
    /// of them are in memory at once: a thousand or so is a good number.
    pub async fn save_all(&self, search: &Search, values: &[T]) -> Result<(), SearchError> {
        if values.is_empty() {
            return Ok(());
        }
        let mut body = BulkOperations::new();
        for value in values {
            let id = value.id();
            let mut one = BulkOperation::index(value).id(key(&id)?);
            if let Some(version) = value.version() {
                one = one.version(version).version_type(VersionType::ExternalGte);
            }
            body.push(one).map_err(|_| SearchError::Form("a document cannot be written as JSON".to_string()))?;
        }
        let request = search.client().bulk(BulkParts::Index(T::INDEX)).body(vec![body]);
        let (_, answer) = search.ask(request.send(), &[]).await?;
        let items = answer["items"].as_array().filter(|it| it.len() == values.len());
        let items = items.ok_or_else(|| SearchError::Form("an answer lacks documents".to_string()))?;
        let mut bad = Vec::new();
        for (item, value) in items.iter().zip(values) {
            let item = &item["index"];
            // 409: a newer one is there.
            if !matches!(item["status"].as_u64(), Some(200..=299 | 409)) {
                bad.push((value.id(), item["error"]["type"].as_str().unwrap_or("no name").to_string()));
            }
        }
        if bad.is_empty() { Ok(()) } else { Err(SearchError::NotSaved(bad)) }
    }

    pub async fn get(&self, search: &Search, id: &str) -> Result<Option<T>, SearchError> {
        let request = search.client().get(GetParts::IndexId(T::INDEX, key(id)?));
        let (status, mut answer) = search.ask(request.send(), &[404]).await?;
        if status == 404 {
            return missing(&answer, "found").map(|_| None);
        }
        read(answer["_source"].take()).map(Some)
    }

    /// Whether there was such a document.
    pub async fn delete(&self, search: &Search, id: &str) -> Result<bool, SearchError> {
        let request = search.client().delete(DeleteParts::IndexId(T::INDEX, key(id)?));
        let (status, answer) = search.ask(request.send(), &[404]).await?;
        if status == 404 {
            return missing(&answer, "result").map(|_| false);
        }
        Ok(true)
    }

    /// Finds documents. If a part of the index does not answer, that is an error, and not a
    /// result that lacks some.
    pub async fn find(&self, search: &Search, query: Query, page: Page) -> Result<Found<T>, SearchError> {
        let mut body = json!({
            "query": query.into_value(),
            "from": page.skip,
            "size": page.limit,
            "track_total_hits": true,
        });
        if !page.sort.is_empty() {
            body["sort"] = Value::Array(page.sort);
        }
        let names = [T::INDEX];
        let request = search.client().search(SearchParts::Index(&names)).allow_partial_search_results(false);
        let (_, mut answer) = search.ask(request.body(body).send(), &[]).await?;
        if answer["timed_out"] != false || answer["_shards"]["failed"] != 0 {
            return Err(SearchError::Incomplete);
        }
        let total = answer["hits"]["total"]["value"].as_u64();
        let (Some(total), Value::Array(hits)) = (total, answer["hits"]["hits"].take()) else {
            return Err(SearchError::Form("the answer has no documents".to_string()));
        };
        let items = hits.into_iter().map(|mut it| read(it["_source"].take())).collect::<Result<_, _>>()?;
        Ok(Found { items, total })
    }

    /// Makes `find` see all that was written until now. For tests: often, it is slow.
    pub async fn refresh(&self, search: &Search) -> Result<(), SearchError> {
        let names = [T::INDEX];
        let indices = search.client().indices();
        search.ask(indices.refresh(IndicesRefreshParts::Index(&names)).send(), &[]).await.map(drop)
    }
}

/// A 404 of a document has this member; that of an index that is not there has an error.
fn missing(answer: &Value, member: &str) -> Result<(), SearchError> {
    match answer.get(member) {
        Some(_) => Ok(()),
        None => Err(SearchError::refused(404, answer["error"]["type"].as_str())),
    }
}
