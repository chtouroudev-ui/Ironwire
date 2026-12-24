//! Checks on what a client sent.

use crate::extract::{Form, FromRequest, Json, Path, Query};
use crate::{AppError, InvalidField, Request};
use http::StatusCode;

/// A type with rules that its fields' types do not say.
///
/// ```
/// use ironwire_web::{Invalid, Validate};
///
/// #[derive(serde::Deserialize)]
/// struct NewItem {
///     name: String,
///     quantity: i32,
/// }
///
/// impl Validate for NewItem {
///     fn validate(&self, invalid: &mut Invalid) {
///         invalid.check((1..=200).contains(&self.name.chars().count()), "name", "must have 1 to 200 characters");
///         invalid.check(self.quantity >= 0, "quantity", "must not be negative");
///     }
/// }
/// ```
///
/// A handler that takes `Valid<Json<NewItem>>` only runs if every rule holds.
/// If not, the client gets 422 with all the fields that break one.
#[diagnostic::on_unimplemented(
    message = "`Valid` does not know the rules of `{Self}`",
    label = "has no rules",
    note = "write them in `impl Validate for ...`, for the type inside of `Json` or `Form`"
)]
pub trait Validate {
    fn validate(&self, invalid: &mut Invalid);
}

/// The fields that break a rule.
#[derive(Debug, Default)]
pub struct Invalid(Vec<InvalidField>);

impl Invalid {
    /// Adds `field` unless `holds`. The message is for the client.
    pub fn check(&mut self, holds: bool, field: &str, message: &str) {
        if !holds {
            self.0.push(InvalidField { field: field.to_string(), message: message.to_string() });
        }
    }

    /// Checks a value inside this one: its fields get `field.` in front.
    pub fn nested(&mut self, field: &str, value: &impl Validate) {
        let mut inner = Invalid::default();
        value.validate(&mut inner);
        self.0.extend(inner.0.into_iter().map(|it| InvalidField { field: format!("{field}.{}", it.field), ..it }));
    }

    /// 422 if a rule was broken.
    pub fn into_result(self) -> Result<(), AppError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let error = AppError::new(StatusCode::UNPROCESSABLE_ENTITY).with_detail("Some fields are not valid.");
        Err(error.with_fields(self.0))
    }
}

/// An argument that passed its own checks: `Valid<Json<T>>`, `Valid<Query<T>>`
/// or `Valid<Path<T>>`, where `T` is `Validate`.
///
/// ```
/// use ironwire_web::{Invalid, Json, Router, Valid, Validate, post};
///
/// #[derive(serde::Deserialize)]
/// struct Order {
///     pieces: u32,
/// }
///
/// impl Validate for Order {
///     fn validate(&self, invalid: &mut Invalid) {
///         invalid.check((1..=100).contains(&self.pieces), "pieces", "must be 1 to 100");
///     }
/// }
///
/// // It only runs with 1 to 100 pieces. Others get a 422 that names the field.
/// async fn order(Valid(Json(order)): Valid<Json<Order>>) -> String {
///     format!("{} pieces", order.pieces)
/// }
///
/// let app = Router::new().route("/orders", post(order)).with_state(());
/// # let _ = app;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Valid<E>(pub E);

impl<S: Sync, E: FromRequest<S, Rejection = AppError> + Validate> FromRequest<S> for Valid<E> {
    type Rejection = AppError;

    const TAKES_BODY: bool = E::TAKES_BODY;

    async fn from_request(request: &mut Request, state: &S) -> Result<Self, AppError> {
        let value = E::from_request(request, state).await?;
        let mut invalid = Invalid::default();
        value.validate(&mut invalid);
        invalid.into_result()?;
        Ok(Valid(value))
    }
}

impl<T: Validate> Validate for Json<T> {
    fn validate(&self, invalid: &mut Invalid) {
        self.0.validate(invalid);
    }
}

impl<T: Validate> Validate for Form<T> {
    fn validate(&self, invalid: &mut Invalid) {
        self.0.validate(invalid);
    }
}

impl<T: Validate> Validate for Query<T> {
    fn validate(&self, invalid: &mut Invalid) {
        self.0.validate(invalid);
    }
}

impl<T: Validate> Validate for Path<T> {
    fn validate(&self, invalid: &mut Invalid) {
        self.0.validate(invalid);
    }
}
