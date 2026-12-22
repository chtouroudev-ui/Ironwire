use crud::Migrator;
use ironwire_config::Settings;
use ironwire_data::{DataConfig, Database};
use ironwire_manage::{Health, Manage, ManageConfig};
use ironwire_web::{BoxError, Config, Server, init_logging};

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    init_logging();
    let settings = Settings::from_env(&["DATABASE_URL", "MANAGEMENT_TOKEN"])?;
    let config = Config::from_variables(settings.variables())?;
    let of_data = DataConfig::from_variables(settings.variables())?;
    let of_manage = ManageConfig::from_variables(settings.variables())?;
    settings.check_unused()?;

    let db = Database::connect(&of_data).await?;
    db.migrate::<Migrator>().await?;

    let asked = db.clone();
    let health = Health::new().check("database", move || {
        let db = asked.clone();
        async move { db.ping().await }
    });
    let manage = Manage::new("crud", env!("CARGO_PKG_VERSION")).health(health);
    let manage = manage.start(of_manage).await?;

    Server::new(crud::app(db.clone()), config).run().await?;
    manage.stop().await;
    db.close().await;
    Ok(())
}
