//! A gRPC service next to ordinary routes, and a client of it.
//!
//! It needs the files `build.rs` and `proto/stock.proto` too. Settings: TLS_CERT_FILE and TLS_KEY_FILE, since gRPC is HTTP/2, which
//! Ironwire speaks over TLS; HTTPS_PORT, and those of `Config`. With grpcurl:
//! `grpcurl -cacert cert.pem -proto proto/stock.proto -d '{"name":"tea"}' localhost:8443 stock.v1.Stock/Count`.

use ironwire_grpc::{Grpc, to_status};
use ironwire_web::{App, AppError, BoxError, Config, Router, Server, TlsConfig, get};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::WatchStream;
use tonic::{Request, Response, Status, Streaming, async_trait};

/// What `build.rs` has made.
mod stock {
    tonic::include_proto!("stock.v1");
}
use stock::stock_server::{Stock, StockServer};
use stock::{Item, Level};

#[derive(Clone, Default)]
struct Shelves(Arc<Mutex<HashMap<String, watch::Sender<i64>>>>);

impl Shelves {
    fn of(&self, name: &str) -> Result<watch::Receiver<i64>, AppError> {
        let shelves = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        shelves.get(name).map(watch::Sender::subscribe).ok_or_else(AppError::not_found)
    }

    fn add(&self, name: String, count: i64) {
        let mut shelves = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        shelves.entry(name).or_insert_with(|| watch::Sender::new(0)).send_modify(|it| *it += count);
    }
}

#[async_trait]
impl Stock for Shelves {
    async fn count(&self, request: Request<Item>) -> Result<Response<Level>, Status> {
        let Item { name } = request.into_inner();
        // An `AppError` of any other crate of Ironwire becomes a status, and its cause stays in the log.
        let count = *self.of(&name).map_err(to_status)?.borrow();
        Ok(Response::new(Level { name, count }))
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
    let shelves = Shelves::default();
    shelves.add("tea".into(), 3);
    let tls = TlsConfig::from_env()?.ok_or_else(|| std::io::Error::other("set TLS_CERT_FILE and TLS_KEY_FILE"))?;
    Server::with_tls(app(shelves), Config::from_env()?, &tls)?.run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_grpc::{Channel, ChannelConfig};
    use stock::stock_client::StockClient;
    use tokio::net::TcpListener;
    use tonic::Code;

    #[tokio::test]
    async fn tea_arrives() {
        let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
        let folder = std::env::temp_dir().join(format!("grpc-example-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (cert, key) = (folder.join("cert.pem"), folder.join("key.pem"));
        std::fs::write(&cert, made.cert.pem()).unwrap();
        std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        let shelves = Shelves::default();
        shelves.add("tea".into(), 3);
        let server = Server::with_tls(app(shelves), Config::default(), &TlsConfig::new(&cert, &key)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://localhost:{}", listener.local_addr().unwrap().port());
        tokio::spawn(server.serve(listener, std::future::pending()));

        // An application makes one `Channel`, keeps it in its state, and clones it.
        let channel = Channel::new(ChannelConfig { root_certificates: Some(cert), ..ChannelConfig::new(url) }).unwrap();
        let mut client = StockClient::new(channel);
        let tea = || Item { name: "tea".into() };
        let mut levels = client.watch(tea()).await.unwrap().into_inner();
        assert_eq!(levels.next().await.unwrap().unwrap().count, 3);
        let parcels = [2, 5].map(|count| Level { name: "tea".into(), count });
        assert_eq!(client.arrived(tokio_stream::iter(parcels)).await.unwrap().into_inner().count, 7);
        while levels.next().await.unwrap().unwrap().count != 10 {}
        assert_eq!(client.count(tea()).await.unwrap().into_inner().count, 10);
        let none = client.count(Item { name: "coffee".into() }).await.unwrap_err();
        assert_eq!(none.code(), Code::NotFound);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
