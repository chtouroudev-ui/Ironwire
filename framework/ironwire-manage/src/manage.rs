//! The routes, and the server for them.

use crate::guard::Guard;
use crate::{Health, ManageConfig, Report};
use ironwire_web::settings::invalid;
use ironwire_web::{
    App, AppError, BoxError, Config, HeaderName, IntoResponse, Json, Query, Response, Router, Server, State, StatusCode,
    get, header,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};

type Heap = Arc<dyn Fn(bool) -> Result<Vec<u8>, BoxError> + Send + Sync>;
type Metrics = Arc<dyn Fn() -> Result<String, BoxError> + Send + Sync>;

/// What there is to say about an application.
#[derive(Clone)]
pub struct Manage {
    begin: Instant,
    info: BTreeMap<String, String>,
    settings: BTreeMap<String, String>,
    health: Health,
    metrics: Option<Metrics>,
    heap: Option<Heap>,
    /// One profile at a time.
    taking: Arc<Semaphore>,
}

const NEVER_KEPT: [(HeaderName, &str); 1] = [(header::CACHE_CONTROL, "no-store")];

impl Manage {
    /// Its name and version, such as `env!("CARGO_PKG_VERSION")`.
    pub fn new(name: &str, version: &str) -> Manage {
        let (settings, health) = (BTreeMap::new(), Health::new());
        let (begin, info, taking) = (Instant::now(), BTreeMap::new(), Arc::new(Semaphore::new(1)));
        let manage = Manage { begin, info, settings, health, metrics: None, heap: None, taking };
        manage.info("name", name).info("version", version)
    }

    /// One thing more for `/info`, such as the commit it was built from.
    pub fn info(mut self, name: &str, value: impl ToString) -> Manage {
        self.info.insert(name.to_string(), value.to_string());
        self
    }

    /// A setting to show in `/settings`. Whoever may ask sees its value: no passwords, and
    /// no addresses with one.
    pub fn setting(mut self, name: &str, value: impl ToString) -> Manage {
        self.settings.insert(name.to_string(), value.to_string());
        self
    }

    pub fn health(mut self, health: Health) -> Manage {
        self.health = health;
        self
    }

    /// The text for `/metrics` in the format of Prometheus, such as from
    /// `ironwire_telemetry::Telemetry::prometheus`.
    pub fn metrics(mut self, text: impl Fn() -> Result<String, BoxError> + Send + Sync + 'static) -> Manage {
        self.metrics = Some(Arc::new(text));
        self
    }

    /// `/heap`: which part of the program holds its memory, such as `ironwire_heap::profile`. With
    /// `?format=pprof`, which is the `true`, for the tools that read that.
    ///
    /// It says something about the program, and work for it: so there has to be a `MANAGEMENT_TOKEN`, also on
    /// an address of this machine, or it does not start. One at a time: a second one gets a 429.
    pub fn heap(mut self, profile: impl Fn(bool) -> Result<Vec<u8>, BoxError> + Send + Sync + 'static) -> Manage {
        self.heap = Some(Arc::new(profile));
        self
    }

    /// The routes, for a test. An error if the settings make no sense.
    pub fn app(self, config: &ManageConfig) -> io::Result<App> {
        config.check()?;
        let mut router = Router::new().route("/health", get(health)).route("/info", get(info));
        if !self.settings.is_empty() {
            router = router.route("/settings", get(settings));
        }
        if self.metrics.is_some() {
            router = router.route("/metrics", get(metrics));
        }
        if self.heap.is_some() {
            if config.token.is_none() {
                return Err(invalid("a profile of the memory needs a MANAGEMENT_TOKEN"));
            }
            router = router.route("/heap", get(heap));
        }
        let guard = Guard(config.token.as_deref().map(Into::into));
        Ok(router.layer(guard).with_state(Arc::new(self)))
    }

    /// Listens until `Running::stop`, or until that is dropped. An error if the settings
    /// make no sense, or if the address is taken.
    pub async fn start(self, config: ManageConfig) -> io::Result<Running> {
        let app = self.app(&config)?;
        let listener = TcpListener::bind(config.address).await?;
        let address = listener.local_addr()?;
        tracing::info!(%address, "listening for those who run this");
        let seconds = Duration::from_secs;
        let limits = Config {
            address,
            max_body: 1 << 10,
            max_bodies: 1 << 20,
            // Whoever says nothing makes room for a probe, also one from the same address.
            max_connections: 100,
            make_room: true,
            first_request_timeout: seconds(2),
            idle_timeout: seconds(30),
            read_timeout: seconds(5),
            request_timeout: seconds(10),
            write_timeout: seconds(5),
            shutdown_delay: seconds(0),
            shutdown_timeout: seconds(2),
            access_log: false,
            ..Config::default()
        };
        let (stop, stopped) = oneshot::channel::<()>();
        // It also ends if `stop` is dropped.
        let stopped = async { drop(stopped.await) };
        let task = tokio::spawn(Server::new(app, limits).quiet().serve(listener, stopped));
        Ok(Running { address, stop, task })
    }
}

/// The server for `Manage`. Keep it until the application has stopped.
#[must_use = "it stops when this is dropped"]
pub struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Running {
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Stops within 2 seconds.
    pub async fn stop(self) {
        drop(self.stop);
        drop(self.task.await);
    }
}

async fn health(State(manage): State<Arc<Manage>>) -> impl IntoResponse {
    let report = manage.health.report().await;
    let status = if report.ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, NEVER_KEPT, Json(Report::clone(&report)))
}

async fn info(State(manage): State<Arc<Manage>>) -> impl IntoResponse {
    let mut info = manage.info.clone();
    info.insert("uptime_seconds".to_string(), manage.begin.elapsed().as_secs().to_string());
    (NEVER_KEPT, Json(info))
}

async fn settings(State(manage): State<Arc<Manage>>) -> impl IntoResponse {
    (NEVER_KEPT, Json(manage.settings.clone()))
}

#[derive(Deserialize)]
struct HeapQuery {
    format: Option<String>,
}

async fn heap(State(manage): State<Arc<Manage>>, Query(query): Query<HeapQuery>) -> Result<Response, AppError> {
    let for_pprof = match query.format.as_deref() {
        None | Some("text") => false,
        Some("pprof") => true,
        Some(_) => return Err(AppError::bad_request("The format is text or pprof.")),
    };
    let Ok(turn) = manage.taking.clone().try_acquire_owned() else {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS));
    };
    let work = move || {
        // Until it has ended, also if nobody waits for it any more.
        let _turn = turn;
        manage.heap.as_ref().map(|it| it(for_pprof)).transpose()
    };
    let profile = spawn_blocking(work).await.map_err(AppError::internal)?.map_err(AppError::internal)?;
    let kind = if for_pprof { "application/octet-stream" } else { "text/plain; charset=utf-8" };
    let headers = [(header::CACHE_CONTROL, "no-store"), (header::CONTENT_TYPE, kind)];
    Ok((headers, profile.unwrap_or_default()).into_response())
}

async fn metrics(State(manage): State<Arc<Manage>>) -> Result<impl IntoResponse, AppError> {
    let text = manage.metrics.as_ref().map(|it| it()).transpose().map_err(AppError::internal)?;
    let kind = "text/plain; version=0.0.4; charset=utf-8";
    Ok(([(header::CACHE_CONTROL, "no-store"), (header::CONTENT_TYPE, kind)], text.unwrap_or_default()))
}
