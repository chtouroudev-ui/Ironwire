//! Functions that answer requests.

use crate::{FromRequest, IntoResponse, Request, Response};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

pub(crate) type Answer = Pin<Box<dyn Future<Output = Response> + Send>>;

/// Something that answers every request that it gets.
pub(crate) trait Endpoint: Send + Sync {
    fn call(self: Arc<Self>, request: Request) -> Answer;
}

/// An `async fn` with at most eight arguments that are `FromRequest`, and a
/// result that is `IntoResponse`. `A` is what the arguments are.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a handler",
    label = "not a handler",
    note = "a handler is an `async fn` whose arguments are all `FromRequest` and whose result is `IntoResponse`"
)]
pub trait Handler<A, S>: Send + Sync + 'static {
    fn call(&self, request: Request, state: &S) -> impl Future<Output = Response> + Send;
}

macro_rules! handler {
    ($($argument:ident)*) => {
        impl<F, R, T, S, $($argument),*> Handler<($($argument,)*), S> for F
        where
            F: Fn($($argument),*) -> R + Send + Sync + 'static,
            R: Future<Output = T> + Send,
            T: IntoResponse,
            S: Send + Sync,
            $($argument: FromRequest<S> + Send,)*
        {
            #[allow(non_snake_case, unused_mut, unused_variables)]
            async fn call(&self, mut request: Request, state: &S) -> Response {
                $(
                    let $argument = match $argument::from_request(&mut request, state).await {
                        Ok(it) => it,
                        Err(rejection) => return rejection.into_response(),
                    };
                )*
                self($($argument),*).await.into_response()
            }
        }
    };
}

handler!();
handler!(A1);
handler!(A1 A2);
handler!(A1 A2 A3);
handler!(A1 A2 A3 A4);
handler!(A1 A2 A3 A4 A5);
handler!(A1 A2 A3 A4 A5 A6);
handler!(A1 A2 A3 A4 A5 A6 A7);
handler!(A1 A2 A3 A4 A5 A6 A7 A8);

/// A handler with its state.
pub(crate) struct WithState<H, A, S> {
    pub handler: Arc<H>,
    pub state: S,
    pub arguments: PhantomData<fn(A)>,
}

impl<H, A, S> Endpoint for WithState<H, A, S>
where
    H: Handler<A, S>,
    A: 'static,
    S: Send + Sync + 'static,
{
    fn call(self: Arc<Self>, request: Request) -> Answer {
        Box::pin(async move {
            let context = request.extensions().get().cloned();
            let response = self.handler.call(request, &self.state).await;
            crate::server::settle(response, context.as_ref())
        })
    }
}
