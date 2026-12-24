//! An application that runs for weeks, and the clients that check its answers: docs/soak.md.
//!
//! Usage (scripts/soak.sh does all of it):
//!   soak certificate FOLDER    makes `cert` and `key` for the name `app`
//!   soak app                   the application, on PORT and, with HTTPS, on HTTPS_PORT
//!   soak load FOLDER RESULTS   asks it, and writes to RESULTS what it finds

mod app;
mod load;
mod record;
mod wire;

use ironwire_web::BoxError;

ironwire_heap::use_it!();

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), BoxError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["certificate", folder] => {
            let made = rcgen::generate_simple_self_signed(["app".to_string()])?;
            std::fs::write(format!("{folder}/cert"), made.cert.pem())?;
            std::fs::write(format!("{folder}/key"), made.signing_key.serialize_pem())?;
            Ok(())
        }
        ["app"] => app::run().await,
        ["load", folder, results] => {
            ironwire_web::init_logging();
            load::run(folder, results).await
        }
        _ => Err("see the first lines of examples/soak/src/main.rs".into()),
    }
}
