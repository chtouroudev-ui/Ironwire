use ironwire_data::{DataConfig, Database};
use ironwire_messaging::{Messaging, MessagingConfig};
use ironwire_telemetry::Telemetry;
use ironwire_web::{BoxError, Config, Server};
use shop::stock::{Migrator, TakeOut, app};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let telemetry = Telemetry::start("stock")?;
    let config = Config::from_env()?;
    let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;

    let orders = messaging.start_consumer("stock", "orders.placed", db.clone(), TakeOut);
    Server::new(app(db.clone()), config).run().await?;
    orders.stop().await;
    db.close().await;
    telemetry.stop().await;
    Ok(())
}
