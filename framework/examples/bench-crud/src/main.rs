use ironwire_data::{DataConfig, Database};
use ironwire_web::{BoxError, Config, Server, init_logging};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    init_logging();
    // The specification wants no access log.
    let config = Config { access_log: false, ..Config::from_env()? };
    let db = Database::connect(&DataConfig::from_env()?).await?;
    Server::new(bench_crud::app(db), config).run().await?;
    Ok(())
}
