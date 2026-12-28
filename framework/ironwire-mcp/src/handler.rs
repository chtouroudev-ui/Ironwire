//! Functions that are tools.

use ironwire_security::Auth;
use ironwire_security::AuthUser;
use ironwire_web::{AppError, FromRef, FromRequest, Json, PeerAddr, Request, RequestId, State, Valid, Validate};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// What a tool can take as an argument.
///
/// `Json<T>`, or `Valid<Json<T>>`, is what the model gives. The others are as in every handler, so that a tool knows
/// its user and has the state. There is no `HeaderMap` and no `Request`: **a tool does not get the access token**,
/// which is for this application and nobody else. To ask another service, use a token of the application's own.
///
/// An argument of your own needs an `impl ToolArgument<S> for It {}`. It finds a request without `Authorization` and
/// `Cookie`, whose body is what the model gives.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be an argument of a tool",
    label = "a tool does not get this",
    note = "`T` in `Json<T>` needs `#[derive(serde::Deserialize, schemars::JsonSchema)]`",
    note = "a tool has no path and no query: all that a model gives is in one `Json<T>`",
    note = "`HeaderMap` and `Request` are left out on purpose: they would have the access token of the user"
)]
pub trait ToolArgument<S>: FromRequest<S, Rejection: Into<AppError>> {
    /// What a model has to give for it.
    fn schema() -> Option<Schema> {
        None
    }
}

impl<S: Sync, T: DeserializeOwned + JsonSchema> ToolArgument<S> for Json<T> {
    fn schema() -> Option<Schema> {
        Some(SchemaSettings::draft2020_12().into_generator().into_root_schema_for::<T>())
    }
}

impl<S: Sync, T: DeserializeOwned + JsonSchema + Validate> ToolArgument<S> for Valid<Json<T>> {
    fn schema() -> Option<Schema> {
        <Json<T> as ToolArgument<S>>::schema()
    }
}

impl<S: Sync, T: FromRef<S>> ToolArgument<S> for State<T> {}
impl<S: Sync> ToolArgument<S> for AuthUser where Auth: FromRef<S> {}
impl<S: Sync> ToolArgument<S> for RequestId {}
impl<S: Sync> ToolArgument<S> for PeerAddr {}

/// An `async fn` with at most eight arguments that are `ToolArgument`, and a `Result<Json<T>, AppError>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a tool",
    label = "not the function of a tool",
    note = "a tool is an `async fn` whose arguments are all `ToolArgument`, at most one of them `Json<T>` with a `T` that \
            is `serde::Deserialize` and `schemars::JsonSchema`, and whose result is `Result<Json<T>, AppError>`"
)]
pub trait ToolHandler<A, S>: Send + Sync + 'static {
    /// The schema of the argument that the model gives, if there is one.
    fn schema() -> Option<Schema>;

    fn call(&self, request: Request, state: &S) -> impl Future<Output = Result<Value, AppError>> + Send;
}

macro_rules! tool {
    ($($argument:ident)*) => {
        impl<F, R, T, S, $($argument),*> ToolHandler<($($argument,)*), S> for F
        where
            F: Fn($($argument),*) -> R + Send + Sync + 'static,
            R: Future<Output = Result<Json<T>, AppError>> + Send,
            T: Serialize + Send,
            S: Send + Sync,
            $($argument: ToolArgument<S> + Send,)*
        {
            fn schema() -> Option<Schema> {
                const { assert!(0 $(+ $argument::TAKES_BODY as usize)* <= 1, "a tool has one `Json`") };
                None$(.or_else($argument::schema))*
            }

            #[allow(non_snake_case, unused_mut, unused_variables)]
            async fn call(&self, mut request: Request, state: &S) -> Result<Value, AppError> {
                $(let $argument = $argument::from_request(&mut request, state).await.map_err(Into::into)?;)*
                let Json(result) = self($($argument),*).await?;
                serde_json::to_value(result).map_err(AppError::internal)
            }
        }
    };
}

tool!();
tool!(A1);
tool!(A1 A2);
tool!(A1 A2 A3);
tool!(A1 A2 A3 A4);
tool!(A1 A2 A3 A4 A5);
tool!(A1 A2 A3 A4 A5 A6);
tool!(A1 A2 A3 A4 A5 A6 A7);
tool!(A1 A2 A3 A4 A5 A6 A7 A8);
