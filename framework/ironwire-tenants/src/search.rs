//! One index for all customers.

use crate::Tenant;
use ironwire_search::{Document, Found, Index, Page, Query, Search, SearchError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::marker::PhantomData;

/// The field that says whose a document is.
const FIELD: &str = "ironwire_tenant";

/// As `Index`, for an index with the documents of all customers: each call is for one of them, and neither finds, reads,
/// changes nor deletes a document of another.
///
/// Two customers can have documents with the same ID. The order of what `find` finds depends a little on the words in the
/// documents of all, since they are counted together.
pub struct TenantIndex<T>(Index<Owned<T>>);

impl<T: Document> Default for TenantIndex<T> {
    fn default() -> Self {
        TenantIndex::new()
    }
}

/// A document as it is in the index.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Owned<T> {
    fields: Map<String, Value>,
    #[serde(skip)]
    id: String,
    #[serde(skip)]
    version: Option<i64>,
    #[serde(skip)]
    value: PhantomData<fn() -> T>,
}

impl<T: Document> Document for Owned<T> {
    const INDEX: &'static str = T::INDEX;

    fn id(&self) -> String {
        self.id.clone()
    }

    fn version(&self) -> Option<i64> {
        self.version
    }
}

fn key(tenant: &Tenant, id: &str) -> Result<String, SearchError> {
    // `Index` cannot see that it is empty behind the name.
    if id.is_empty() { Err(SearchError::Form("a document has no usable id".into())) } else { Ok(tenant.key(id)) }
}

impl<T: Document> Owned<T> {
    fn new(tenant: &Tenant, value: &T) -> Result<Owned<T>, SearchError> {
        let Ok(Value::Object(mut fields)) = serde_json::to_value(value) else {
            return Err(SearchError::Form("a document is not an object of JSON".into()));
        };
        // After the others, so that none of them takes its place.
        fields.insert(FIELD.into(), tenant.name().into());
        Ok(Owned { fields, id: key(tenant, &value.id())?, version: value.version(), value: PhantomData })
    }

    /// The document, if it is one of this customer.
    fn open(mut self, tenant: &Tenant) -> Result<T, SearchError> {
        if self.fields.remove(FIELD).as_ref().and_then(Value::as_str) != Some(tenant.name()) {
            return Err(SearchError::Form("a document belongs to another customer".into()));
        }
        serde_json::from_value(self.fields.into())
            .map_err(|_| SearchError::Form("a document has another form than its type".into()))
    }
}

impl<T: Document> TenantIndex<T> {
    pub const fn new() -> TenantIndex<T> {
        TenantIndex(Index::new())
    }

    /// As `Index::create`: these fields, and one for the customer.
    pub async fn create(&self, search: &Search, mut fields: Value) -> Result<bool, SearchError> {
        let Some(all) = fields.as_object_mut() else {
            return Err(SearchError::Form("the fields of an index are not an object of JSON".into()));
        };
        all.insert(FIELD.into(), json!({ "type": "keyword" }));
        self.0.create(search, fields).await
    }

    /// As `Index::save`.
    pub async fn save(&self, search: &Search, tenant: &Tenant, value: &T) -> Result<bool, SearchError> {
        self.0.save(search, &Owned::new(tenant, value)?).await
    }

    /// As `Index::save_and_wait`.
    pub async fn save_and_wait(&self, search: &Search, tenant: &Tenant, value: &T) -> Result<bool, SearchError> {
        self.0.save_and_wait(search, &Owned::new(tenant, value)?).await
    }

    /// As `Index::save_all`.
    pub async fn save_all(&self, search: &Search, tenant: &Tenant, values: &[T]) -> Result<(), SearchError> {
        let all = values.iter().map(|it| Owned::new(tenant, it)).collect::<Result<Vec<_>, _>>()?;
        self.0.save_all(search, &all).await
    }

    /// As `Index::get`. A document of another customer is `None`.
    pub async fn get(&self, search: &Search, tenant: &Tenant, id: &str) -> Result<Option<T>, SearchError> {
        self.0.get(search, &key(tenant, id)?).await?.map(|it| it.open(tenant)).transpose()
    }

    /// As `Index::delete`. There is no document of another customer.
    pub async fn delete(&self, search: &Search, tenant: &Tenant, id: &str) -> Result<bool, SearchError> {
        self.0.delete(search, &key(tenant, id)?).await
    }

    /// As `Index::find`, in the documents of this customer, whatever the query asks for.
    pub async fn find(
        &self,
        search: &Search,
        tenant: &Tenant,
        query: Query,
        page: Page,
    ) -> Result<Found<T>, SearchError> {
        let found = self.0.find(search, query.eq(FIELD, tenant.name()), page).await?;
        let items = found.items.into_iter().map(|it| it.open(tenant)).collect::<Result<_, _>>()?;
        Ok(Found { items, total: found.total })
    }

    /// As `Index::refresh`, for tests.
    pub async fn refresh(&self, search: &Search) -> Result<(), SearchError> {
        self.0.refresh(search).await
    }
}
