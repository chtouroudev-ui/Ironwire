//! The program: `BOARD_LIST=applications.json ironwire-board`, and then http://127.0.0.1:8095.
//!
//! | Variable | |
//! |---|---|
//! | `BOARD_LIST` | the file with the applications, as `List::read` says |
//! | `BOARD_EVERY_SECONDS` | how long to wait before it asks an instance again. 10 |
//! | `BOARD_PASSWORD` | what a browser has to send, at least 16 characters. It has to be there if others can reach the address |
//! | `HOST`, `PORT`, `TLS_CERT_FILE` ... | those of every application. 127.0.0.1:8095 |

use ironwire_board::{Board, List};
use ironwire_web::settings::{invalid, optional, required};
use ironwire_web::{BoxError, Config, Server};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let variable = |name: &str| std::env::var(name).ok();
    let config = Config::from_variables(|name| variable(name).or_else(|| (name == "PORT").then(|| "8095".into())))?;
    let password: Option<String> = optional(&variable, "BOARD_PASSWORD")?;
    let seconds: u64 = optional(&variable, "BOARD_EVERY_SECONDS")?.unwrap_or(10);
    if !(1..=3600).contains(&seconds) {
        return Err(invalid("BOARD_EVERY_SECONDS is a number from 1 to 3600").into());
    }
    let is_open = !config.address.ip().to_canonical().is_loopback();
    if is_open && password.is_none() {
        return Err(invalid("others can reach HOST, so BOARD_PASSWORD has to be set").into());
    }
    if is_open && variable("TLS_CERT_FILE").is_none() {
        tracing::warn!(
            "without TLS_CERT_FILE, whoever is on the way can read BOARD_PASSWORD, unless a proxy in front does HTTPS"
        );
    }
    let board = Board::new(List::read(required(&variable, "BOARD_LIST")?)?)?;
    let app = board.app(password.as_deref())?;
    let watching = board.watch(Duration::from_secs(seconds));
    Server::new(app, config).run().await?;
    drop(watching);
    Ok(())
}
