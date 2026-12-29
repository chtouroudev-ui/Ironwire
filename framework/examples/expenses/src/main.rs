use expenses::{Desk, Migrator, app};
use ironwire_data::{DataConfig, Database};
use ironwire_security::{Auth, Oidc, OidcConfig, PostgresStore};
use ironwire_web::{BoxError, Config, Server, init_logging, settings};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    init_logging();
    let config = Config::from_env()?;
    let url: String = settings::required(&|name| std::env::var(name).ok(), "APP_URL")?;
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    let oidc = Oidc::discover(OidcConfig::from_env()?, PostgresStore::new(db.clone())).await?;
    let auth = Auth::new().with_sessions(oidc.sessions());
    Server::new(app(Desk::new(db.clone(), auth, &url), oidc.routes()), config).run().await?;
    db.close().await;
    Ok(())
}
