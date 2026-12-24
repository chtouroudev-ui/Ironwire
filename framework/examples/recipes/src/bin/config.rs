//! Settings from files, below those of the environment, and settings of your own.
//!
//! Needs: ironwire-web, ironwire-config, tokio.
//! `config.toml`, or `config.prod.toml` with PROFILES=prod:
//!
//! ```toml
//! port = 9000
//! shop.page_size = 20      # SHOP_PAGE_SIZE
//! ```

use ironwire_config::Settings;
use ironwire_web::{App, Config, Router, Server, State, get, settings};

#[derive(Clone)]
struct Shop {
    page_size: u32,
}

impl Shop {
    /// From a function, so that a test needs no environment.
    fn from_variables(variable: impl Fn(&str) -> Option<String>) -> std::io::Result<Shop> {
        let page_size = settings::optional(&variable, "SHOP_PAGE_SIZE")?.unwrap_or(50);
        if !(1..=100).contains(&page_size) {
            return Err(settings::invalid("SHOP_PAGE_SIZE has to be 1 to 100"));
        }
        Ok(Shop { page_size })
    }
}

fn app(shop: Shop) -> App {
    Router::new().route("/", get(async |State(shop): State<Shop>| shop.page_size.to_string())).with_state(shop)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    // A file that has one of these names is an error: a secret comes from the environment, or from
    // the file that DATABASE_URL_FILE names.
    let settings = Settings::from_env(&["DATABASE_URL"])?;
    let config = Config::from_variables(settings.variables())?;
    let shop = Shop::from_variables(settings.variables())?;
    // After all of them were read: is one misspelled?
    settings.check_unused()?;
    Server::new(app(shop), config).run().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(value: &'static str) -> std::io::Result<Shop> {
        Shop::from_variables(|name| (name == "SHOP_PAGE_SIZE").then(|| value.to_string()))
    }

    #[test]
    fn a_setting_is_checked() {
        assert_eq!(Shop::from_variables(|_| None).unwrap().page_size, 50);
        assert_eq!(read("20").unwrap().page_size, 20);
        assert!(read("0").is_err() && read("many").is_err());
    }
}
