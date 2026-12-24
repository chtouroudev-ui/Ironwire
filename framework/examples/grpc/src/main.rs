//! A gRPC service next to ordinary routes, which asks another one of its kind.
//!
//! It needs the files `build.rs` and `proto/stock.proto` too. Settings: TLS_CERT_FILE and TLS_KEY_FILE, since gRPC is HTTP/2, which
//! Ironwire speaks over TLS; HTTPS_PORT, and those of `Config`; SUPPLIER_URL, the address of the other one, if there is one. With grpcurl:
//! `grpcurl -cacert cert.pem -proto proto/stock.proto -d '{"name":"tea"}' localhost:8443 stock.v1.Stock/Count`.

use ironwire_grpc::{Channel, ChannelConfig, Grpc, opaque, to_status};
use ironwire_web::{App, AppError, BoxError, Config, Router, Server, TlsConfig, get};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::WatchStream;
use tonic::{Code, Request, Response, Status, Streaming, async_trait};

/// What `build.rs` has made.
mod stock {
    tonic::include_proto!("stock.v1");
}
use stock::stock_client::StockClient;
use stock::stock_server::{Stock, StockServer};
use stock::{Item, Level};

#[derive(Clone, Default)]
struct Shelves {
    all: Arc<Mutex<HashMap<String, watch::Sender<i64>>>>,
    /// Who may have what is not here. One connection for all calls: its clones share it.
    supplier: Option<StockClient<Channel>>,
}

impl Shelves {
    fn of(&self, name: &str) -> Result<watch::Receiver<i64>, AppError> {
        let shelves = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        shelves.get(name).map(watch::Sender::subscribe).ok_or_else(AppError::not_found)
    }

    fn add(&self, name: String, count: i64) {
        let mut shelves = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        shelves.entry(name).or_insert_with(|| watch::Sender::new(0)).send_modify(|it| *it += count);
    }
}

#[async_trait]
impl Stock for Shelves {
    async fn count(&self, request: Request<Item>) -> Result<Response<Level>, Status> {
        let Item { name } = request.into_inner();
        let here = self.of(&name).map(|it| *it.borrow());
        if let (Err(_), Some(mut supplier)) = (&here, self.supplier.clone()) {
            return match supplier.count(Item { name: name.clone() }).await {
                Ok(answer) => Ok(Response::new(answer.into_inner())),
                // What the client may know, in our own words.
                Err(error) if error.code() == Code::NotFound => Err(Status::not_found("nobody has it")),
                // `?` alone would tell the client what the supplier says, with all its metadata.
                Err(error) => Err(opaque(error)),
            };
        }
        // An `AppError` of any other crate of Ironwire becomes a status, and its cause stays in the log.
        Ok(Response::new(Level { name, count: here.map_err(to_status)? }))
    }

    type WatchStream = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<Level, Status>> + Send>>;

    async fn watch(&self, request: Request<Item>) -> Result<Response<Self::WatchStream>, Status> {
        let Item { name } = request.into_inner();
        let counts = WatchStream::new(self.of(&name).map_err(to_status)?);
        // A client that is slow gets the last count, and no list of old ones that grows.
        Ok(Response::new(Box::pin(counts.map(move |count| Ok(Level { name: name.clone(), count })))))
    }

    async fn arrived(&self, request: Request<Streaming<Level>>) -> Result<Response<Level>, Status> {
        let mut parcels = request.into_inner();
        let mut all = 0;
        while let Some(Level { name, count }) = parcels.message().await? {
            if !(1..=1000).contains(&count) {
                return Err(Status::invalid_argument("from 1 to 1000 pieces"));
            }
            self.add(name, count);
            all += count;
        }
        Ok(Response::new(Level { name: String::new(), count: all }))
    }
}

fn app(shelves: Shelves) -> App {
    // `.signed_in(&auth)`, with the feature `security`, asks for a token.
    let services = Grpc::new()
        .service(StockServer::new(shelves))
        // For Kubernetes and load balancers. Ask your database here.
        .health(async || Ok::<_, BoxError>(()));
    Router::new().route("/", get(async || "hello")).merge(services.into_router()).with_state(())
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let supplier = std::env::var("SUPPLIER_URL").ok().map(|it| Channel::new(ChannelConfig::new(it))).transpose()?;
    let shelves = Shelves { supplier: supplier.map(StockClient::new), ..Shelves::default() };
    shelves.add("tea".into(), 3);
    let tls = TlsConfig::from_env()?.ok_or_else(|| std::io::Error::other("set TLS_CERT_FILE and TLS_KEY_FILE"))?;
    Server::with_tls(app(shelves), Config::from_env()?, &tls)?.run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Runs it, and gives a client of it.
    async fn start(name: &str, shelves: Shelves) -> StockClient<Channel> {
        let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
        let folder = std::env::temp_dir().join(format!("grpc-example-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (cert, key) = (folder.join("cert.pem"), folder.join("key.pem"));
        std::fs::write(&cert, made.cert.pem()).unwrap();
        std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        let server = Server::with_tls(app(shelves), Config::default(), &TlsConfig::new(&cert, &key)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://localhost:{}", listener.local_addr().unwrap().port());
        tokio::spawn(server.serve(listener, std::future::pending()));
        let channel = Channel::new(ChannelConfig { root_certificates: Some(cert), ..ChannelConfig::new(url) }).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        StockClient::new(channel)
    }

    fn item(name: &str) -> Item {
        Item { name: name.into() }
    }

    #[tokio::test]
    async fn tea_arrives() {
        let shelves = Shelves::default();
        shelves.add("tea".into(), 3);
        let mut client = start("tea", shelves).await;
        let mut levels = client.watch(item("tea")).await.unwrap().into_inner();
        assert_eq!(levels.next().await.unwrap().unwrap().count, 3);
        let parcels = [2, 5].map(|count| Level { name: "tea".into(), count });
        assert_eq!(client.arrived(tokio_stream::iter(parcels)).await.unwrap().into_inner().count, 7);
        while levels.next().await.unwrap().unwrap().count != 10 {}
        assert_eq!(client.count(item("tea")).await.unwrap().into_inner().count, 10);
        assert_eq!(client.count(item("coffee")).await.unwrap_err().code(), Code::NotFound);
    }

    #[tokio::test]
    async fn the_supplier_has_coffee() {
        let far = Shelves::default();
        far.add("coffee".into(), 100);
        let supplier = Some(start("far", far).await);
        let mut client = start("near", Shelves { supplier, ..Shelves::default() }).await;
        assert_eq!(client.count(item("coffee")).await.unwrap().into_inner().count, 100);
        let none = client.count(item("milk")).await.unwrap_err();
        assert_eq!((none.code(), none.message()), (Code::NotFound, "nobody has it"));
        // One that is not there.
        let gone = StockClient::new(Channel::new(ChannelConfig::new("https://localhost:1")).unwrap());
        let mut client = start("alone", Shelves { supplier: Some(gone), ..Shelves::default() }).await;
        let error = client.count(item("coffee")).await.unwrap_err();
        assert_eq!((error.code(), error.message()), (Code::Unavailable, "Service Unavailable"));
    }
}
