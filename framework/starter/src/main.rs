use ironwire_data::{DataConfig, Database};
use ironwire_web::{BoxError, Config, Server, init_logging};
use starter::Migrator;

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    init_logging();
    let config = Config::from_env()?;
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    Server::new(starter::app(db.clone()), config).run().await?;
    db.close().await;
    Ok(())
}
