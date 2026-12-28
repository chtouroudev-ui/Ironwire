//! Events that say whose they are.

use crate::Tenant;
use ironwire_data::sea_orm::DatabaseTransaction;
use ironwire_messaging::Event;
use ironwire_web::AppError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Out<'a, T> {
    tenant: &'a str,
    data: &'a T,
}

#[derive(Deserialize)]
struct In<T> {
    tenant: String,
    data: T,
}

impl Tenant {
    /// As `ironwire_messaging::publish`, with the name of the customer: the data is `{"tenant": ..., "data": ...}`. The
    /// transaction becomes one of this customer, and it is a 500 if it is one of another.
    pub async fn publish(
        &self,
        transaction: &DatabaseTransaction,
        subject: &str,
        data: &impl Serialize,
    ) -> Result<String, AppError> {
        self.enter(transaction).await?;
        ironwire_messaging::publish(transaction, subject, &Out { tenant: self.name(), data }).await
    }

    /// For a handler of events: whose event it is, and its data. From here on, the transaction is one of this customer.
    ///
    /// It believes the event. Whoever can write to the broker can name any customer, so let only your services do that.
    pub async fn receive<T: DeserializeOwned>(
        event: &Event,
        transaction: &DatabaseTransaction,
    ) -> Result<(Tenant, T), AppError> {
        let In { tenant, data } = event.json()?;
        let tenant = Tenant::known(&tenant)?;
        tenant.enter(transaction).await?;
        Ok((tenant, data))
    }
}
