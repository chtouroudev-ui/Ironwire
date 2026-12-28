//! Which customer a request is for.

use crate::Tenant;
use ironwire_security::{Auth, AuthUser};
use ironwire_web::{AppError, FromRef, FromRequest, IntoResponse, Request, Response, StatusCode};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower_layer::Layer;
use tower_service::Service;

type Find = dyn Fn(&AuthUser) -> Option<String> + Send + Sync;

/// Is with a request that `require` has let pass.
#[derive(Clone)]
pub(crate) struct Current {
    pub tenant: Tenant,
    pub user: AuthUser,
}

/// How an application knows for which customer a request is: by who is signed in, and by nothing else. It has to be the
/// state, or `FromRef` it.
#[derive(Clone)]
pub struct Tenants {
    auth: Auth,
    find: Arc<Find>,
}

impl fmt::Debug for Tenants {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tenants").finish_non_exhaustive()
    }
}

impl Tenants {
    /// By a claim of the token or of the sign-in, such as `org_id`: a text or a whole number. It has to be one that the
    /// identity provider sets, and that a user cannot change in a profile.
    ///
    /// If `auth` takes the word of two issuers, the same name has to be the same customer at both. If not, use
    /// [`by`](Tenants::by), and look at `user.issuer()`.
    pub fn by_claim(auth: &Auth, claim: &str) -> Tenants {
        let claim = claim.to_string();
        Tenants::by(auth, move |user| {
            user.claim::<String>(&claim).or_else(|| user.claim::<u64>(&claim).map(|it| it.to_string()))
        })
    }

    /// By what `find` says about the user. `None` is a user without a customer.
    pub fn by(auth: &Auth, find: impl Fn(&AuthUser) -> Option<String> + Send + Sync + 'static) -> Tenants {
        Tenants { auth: auth.clone(), find: Arc::new(find) }
    }

    /// A middleware for `route_layer`: 401 unless somebody is signed in, and 403 unless they have a customer. Those inside
    /// of it, which are the ones added before, find the customer with [`Tenant::of`].
    pub fn require(&self) -> RequireTenant {
        RequireTenant(self.clone())
    }

    async fn current(&self, request: &mut Request) -> Result<Current, AppError> {
        let user = AuthUser::from_request(request, &self.auth).await?;
        let tenant = (self.find)(&user).and_then(|it| Tenant::read(&it));
        let tenant = tenant.ok_or_else(|| {
            AppError::new(StatusCode::FORBIDDEN).with_detail("You belong to no customer of this application.")
        })?;
        // Another `Tenants` around this one has found another customer.
        if request.extensions().get::<Current>().is_some_and(|it| it.tenant != tenant) {
            return Err(AppError::internal("two `Tenants` name two customers for one request"));
        }
        Ok(Current { tenant, user })
    }
}

impl<S: Sync> FromRequest<S> for Tenant
where
    Tenants: FromRef<S>,
{
    type Rejection = AppError;

    async fn from_request(request: &mut Request, state: &S) -> Result<Tenant, AppError> {
        Ok(Tenants::from_ref(state).current(request).await?.tenant)
    }
}

/// Lets a request pass if its user has a customer: [`Tenants::require`].
#[derive(Clone, Debug)]
pub struct RequireTenant(Tenants);

impl<S> Layer<S> for RequireTenant {
    type Service = OfTenant<S>;

    fn layer(&self, inner: S) -> OfTenant<S> {
        OfTenant { tenants: self.0.clone(), inner }
    }
}

/// What `RequireTenant` makes of a service.
#[derive(Clone, Debug)]
pub struct OfTenant<S> {
    tenants: Tenants,
    inner: S,
}

impl<S> Service<Request> for OfTenant<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        // The one that was polled, as `tower` asks.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let tenants = self.tenants.clone();
        Box::pin(async move {
            match tenants.current(&mut request).await {
                Ok(current) => {
                    request.extensions_mut().insert(current);
                    inner.call(request).await
                }
                Err(error) => Ok(error.into_response()),
            }
        })
    }
}
