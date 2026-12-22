use ironwire_client::{Client, ClientConfig};
use ironwire_data::{DataConfig, Database};
use ironwire_messaging::{Messaging, MessagingConfig};
use ironwire_telemetry::Telemetry;
use ironwire_web::settings::required;
use ironwire_web::{BoxError, Config, Server};
use shop::orders::{Migrator, app};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let telemetry = Telemetry::start("orders")?;
    let config = Config::from_env()?;
    let stock = required(&|name: &str| std::env::var(name).ok(), "STOCK_URL")?;
    let stock = Client::new(ClientConfig::from_env()?.with_base_url(stock))?;
    let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;

    let relay = messaging.start_relay(db.clone());
    Server::new(app(db.clone(), stock), config).run().await?;
    // The last requests are answered. Now what they published, then the rest.
    relay.stop().await;
    db.close().await;
    telemetry.stop().await;
    Ok(())
}
