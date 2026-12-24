//! `grpc.health.v1.Health`.

use ironwire_web::{BoxError, Fresh, is_stopping};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};
use tonic_health::pb::health_check_response::ServingStatus;
use tonic_health::pb::health_server::Health;
use tonic_health::pb::{HealthCheckRequest, HealthCheckResponse};

pub(crate) type Check = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>> + Send + Sync>;

/// How often `watch` looks.
const OFTEN: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct Watched {
    names: Vec<&'static str>,
    check: Check,
    /// For all who ask: anybody may, as often as they like.
    last: Fresh<ServingStatus>,
}

impl Watched {
    pub fn new(names: Vec<&'static str>, check: Check) -> Watched {
        Watched { names, check, last: Fresh::default() }
    }

    fn knows(&self, name: &str) -> bool {
        // The empty name is the whole server.
        name.is_empty() || self.names.contains(&name)
    }

    async fn status(&self, extensions: &tonic::Extensions) -> ServingStatus {
        if is_stopping(extensions) {
            return ServingStatus::NotServing;
        }
        self.last.get(ServingStatus::NotServing, || look(self.check.clone())).await
    }
}

async fn look(check: Check) -> ServingStatus {
    let error = match timeout(Duration::from_secs(2), check()).await {
        Ok(Ok(())) => return ServingStatus::Serving,
        Ok(Err(error)) => error,
        Err(elapsed) => elapsed.into(),
    };
    tracing::warn!(error = %error, "not ready");
    ServingStatus::NotServing
}

fn say(status: ServingStatus) -> HealthCheckResponse {
    HealthCheckResponse { status: status.into() }
}

#[tonic::async_trait]
impl Health for Watched {
    async fn check(&self, request: Request<HealthCheckRequest>) -> Result<Response<HealthCheckResponse>, Status> {
        if !self.knows(&request.get_ref().service) {
            return Err(Status::not_found("there is no such service"));
        }
        Ok(Response::new(say(self.status(request.extensions()).await)))
    }

    type WatchStream = ReceiverStream<Result<HealthCheckResponse, Status>>;

    async fn watch(&self, request: Request<HealthCheckRequest>) -> Result<Response<Self::WatchStream>, Status> {
        let (sender, answers) = mpsc::channel(1);
        let watched = self.clone();
        tokio::spawn(async move {
            let (_, extensions, request) = request.into_parts();
            let mut last = None;
            loop {
                let now = if watched.knows(&request.service) {
                    watched.status(&extensions).await
                } else {
                    ServingStatus::ServiceUnknown
                };
                if last.replace(now) != Some(now) && sender.send(Ok(say(now))).await.is_err() {
                    return;
                }
                tokio::select! {
                    () = sleep(OFTEN) => {}
                    // The call is over.
                    () = sender.closed() => return,
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(answers)))
    }
}
