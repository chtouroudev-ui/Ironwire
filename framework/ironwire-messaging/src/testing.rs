//! A NATS server for one test.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

/// The program at `NATS_SERVER`, or the one that `scripts/nats-server.sh` puts
/// into `target/`. It listens on 127.0.0.1 and has a folder of its own.
pub struct TestNats {
    pub url: String,
    port: u16,
    folder: PathBuf,
    process: Option<Child>,
}

/// A port that is free now.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").and_then(|it| it.local_addr()).expect("there is no free port").port()
}

impl TestNats {
    /// A server that does not run yet.
    pub fn new() -> TestNats {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("ironwire-nats-{}-{count}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let port = free_port();
        TestNats { url: format!("nats://127.0.0.1:{port}"), port, folder, process: None }
    }

    /// Starts it, or starts it again with what it had stored.
    ///
    /// # Panics
    ///
    /// If it does not run.
    pub async fn start(&mut self) {
        let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../target/nats-server").to_string();
        let program = std::env::var("NATS_SERVER").unwrap_or(target);
        let mut command = Command::new(&program);
        command.args(["--addr", "127.0.0.1", "--port", &self.port.to_string(), "--jetstream", "--store_dir"]);
        command.arg(&self.folder).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        self.process = Some(command.spawn().unwrap_or_else(|it| panic!("{program}: {it}; see scripts/nats-server.sh")));
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", self.port)).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("nats-server does not listen");
    }

    /// Ends it at once, with SIGKILL.
    pub async fn kill(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.kill().await.expect("cannot kill nats-server");
        }
    }

    /// Deletes what it has stored. It must not run.
    pub fn forget(&self) {
        assert!(self.process.is_none(), "it still runs");
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Default for TestNats {
    fn default() -> Self {
        TestNats::new()
    }
}

impl Drop for TestNats {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
