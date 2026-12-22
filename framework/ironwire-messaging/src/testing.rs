//! A NATS server for one test.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::net::{TcpSocket, TcpStream};
use tokio::process::{Child, Command};

/// The program at `NATS_SERVER`, or the one that `scripts/nats-server.sh` puts
/// into `target/`. It listens on 127.0.0.1 and has a folder of its own.
pub struct TestNats {
    pub url: String,
    /// `max_payload` of the server, from its next start on.
    pub max_payload: Option<usize>,
    port: u16,
    /// Has the port also while the server does not run, so that nobody else gets
    /// it. It does not listen, and allows the server to.
    _socket: TcpSocket,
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
        let socket = TcpSocket::new_v4().expect("cannot make a socket");
        socket.set_reuseaddr(true).expect("cannot share a port");
        socket.bind(([127, 0, 0, 1], 0).into()).expect("there is no free port");
        let port = socket.local_addr().expect("a socket without an address").port();
        let url = format!("nats://127.0.0.1:{port}");
        TestNats { url, max_payload: None, port, _socket: socket, folder, process: None }
    }

    /// Starts it, or starts it again with what it had stored.
    ///
    /// # Panics
    ///
    /// If it ends, or does not listen after a minute.
    pub async fn start(&mut self) {
        let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../target/nats-server").to_string();
        let program = std::env::var("NATS_SERVER").unwrap_or(target);
        let mut command = Command::new(&program);
        command.args(["--addr", "127.0.0.1", "--port", &self.port.to_string(), "--jetstream", "--store_dir"]);
        if let Some(limit) = self.max_payload {
            // It has no argument for this.
            std::fs::create_dir_all(&self.folder).expect("cannot make a folder");
            let file = self.folder.join("nats.conf");
            std::fs::write(&file, format!("max_payload: {limit}\n")).expect("cannot write the settings of NATS");
            command.arg(&self.folder).arg("--config").arg(file);
        } else {
            command.arg(&self.folder);
        }
        command.stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        let process = command.spawn().unwrap_or_else(|it| panic!("{program}: {it}; see scripts/nats-server.sh"));
        let process = self.process.insert(process);
        let start = Instant::now();
        while TcpStream::connect(("127.0.0.1", self.port)).await.is_err() {
            if let Some(status) = process.try_wait().expect("cannot ask for nats-server") {
                panic!("nats-server ended: {status}");
            }
            assert!(start.elapsed() < Duration::from_secs(60), "nats-server does not listen");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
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
