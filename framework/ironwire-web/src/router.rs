//! Routes, middleware, and the application that they make.

use crate::fresh::Fresh;
use crate::extract::Pattern;
use crate::handler::{Answer, Endpoint, Handler, WithState};
use crate::server::{Context, settle};
use crate::trace::RouteName;
use crate::{AppError, Body, BoxError, IntoResponse, Json, Request, Response};
use bytes::Bytes;
use http::{HeaderValue, Method, StatusCode, header};
use ironwire_core::{Dispatch, RouteTable};
use std::convert::Infallible;
use std::future::poll_fn;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;
use tower_layer::Layer;
use tower_service::Service;

type Build<S> = Arc<dyn Fn(&S) -> Arc<dyn Endpoint> + Send + Sync>;
type Wrap = Arc<dyn Fn(Arc<dyn Endpoint>) -> Arc<dyn Endpoint> + Send + Sync>;
type Checked = Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>>;
type Allowed = Pin<Box<dyn Future<Output = Result<(), AppError>> + Send>>;
type Rule<S> = Arc<dyn Fn(S, Request<()>) -> Allowed + Send + Sync>;
pub(crate) type BeforeBody = Arc<dyn Fn(Request<()>) -> Allowed + Send + Sync>;
type Check<S> = Arc<dyn Fn(S) -> Checked + Send + Sync>;
pub(crate) type OnError = Arc<dyn Fn(&AppError) -> Response + Send + Sync>;

/// The handlers of one path, by method: `get(show).put(replace)`.
pub struct Methods<S>(Vec<(Method, Build<S>, Option<Duration>)>);

macro_rules! methods {
    ($($name:ident $method:ident)*) => {
        $(
            #[doc = concat!("Answers `", stringify!($method), "` with `handler`.")]
            pub fn $name<A: 'static, S: Clone + Send + Sync + 'static>(handler: impl Handler<A, S>) -> Methods<S> {
                on(Method::$method, handler)
            }
        )*
        impl<S: Clone + Send + Sync + 'static> Methods<S> {
            $(
                #[doc = concat!("Also answers `", stringify!($method), "`, with `handler`.")]
                pub fn $name<A: 'static>(self, handler: impl Handler<A, S>) -> Methods<S> {
                    self.on(Method::$method, handler)
                }
            )*
        }
    };
}

methods! { get GET post POST put PUT patch PATCH delete DELETE }

/// Answers `method` with `handler`.
pub fn on<A: 'static, S: Clone + Send + Sync + 'static>(method: Method, handler: impl Handler<A, S>) -> Methods<S> {
    Methods(Vec::new()).on(method, handler)
}

impl<S: Clone + Send + Sync + 'static> Methods<S> {
    /// Also answers `method`, with `handler`.
    pub fn on<A: 'static>(mut self, method: Method, handler: impl Handler<A, S>) -> Methods<S> {
        let handler = Arc::new(handler);
        let build = move |state: &S| -> Arc<dyn Endpoint> {
            Arc::new(WithState { handler: handler.clone(), state: state.clone(), arguments: PhantomData })
        };
        self.0.push((method, Arc::new(build), None));
        self
    }

    /// Runs these handlers as soon as the head of a request has arrived, and gives them its body as a
    /// stream that they read while the client sends it. They get `longest` instead of
    /// `Config::request_timeout` until they answer, and can go on to read while their answer is sent.
    ///
    /// The handler has to limit what it takes: `Config::max_body` and `Config::read_timeout` are for bodies
    /// that arrive whole, and so are the arguments that take one, such as `Bytes`, which hold it to
    /// `max_body` and not to a time.
    ///
    /// **This is for HTTP/2.** Over HTTP/1.1 and HTTP/3 the whole body arrives first, as for any handler, with
    /// the limits for that. If the client takes its request back, the handler is dropped where it waits.
    pub fn streamed(mut self, longest: Duration) -> Methods<S> {
        self.0.iter_mut().for_each(|it| it.2 = Some(longest));
        self
    }
}

struct Route<S> {
    method: Method,
    pattern: String,
    build: Build<S>,
    wraps: Vec<Wrap>,
    /// How long its handler has, if it takes a body as a stream.
    streamed: Option<Duration>,
}

/// Routes and middleware, for an application whose state is an `S`.
///
/// Every application also answers `GET /health` with `{"status":"ok"}` as long
/// as it runs, and `GET /ready` with 503 once it is stopping or when a
/// `ready_check` fails, unless it has these routes itself.
///
/// ```
/// use ironwire_web::{Path, Router, SafeHeaders, State, get};
///
/// #[derive(Clone)]
/// struct Shop {
///     name: &'static str,
/// }
///
/// async fn list(State(shop): State<Shop>) -> String {
///     format!("the items of {}", shop.name)
/// }
///
/// async fn show(Path(id): Path<u32>) -> String {
///     format!("item {id}")
/// }
///
/// async fn add(name: String) -> String {
///     format!("{name} is new")
/// }
///
/// let items = Router::new().route("/", get(list).post(add)).route("/:id", get(show));
/// let app = Router::new().nest("/items", items).layer(SafeHeaders).with_state(Shop { name: "Ada" });
/// # let _ = app;
/// ```
pub struct Router<S = ()> {
    routes: Vec<Route<S>>,
    layers: Vec<Wrap>,
    checks: Vec<Check<S>>,
    on_error: Option<OnError>,
    before_body: Option<Rule<S>>,
}

impl<S: Clone + Send + Sync + 'static> Default for Router<S> {
    fn default() -> Router<S> {
        Router::new()
    }
}

impl<S: Clone + Send + Sync + 'static> Router<S> {
    pub fn new() -> Router<S> {
        Router { routes: Vec::new(), layers: Vec::new(), checks: Vec::new(), on_error: None, before_body: None }
    }

    /// Adds the handlers of a path. A segment that starts with `:` matches any
    /// segment that is not empty, and is a parameter for `Path`.
    ///
    /// The order of routes does not matter: `/users/me` goes before
    /// `/users/:id`. `HEAD` is answered as `GET` if it has no handler.
    ///
    /// # Panics
    ///
    /// If the pattern is not valid.
    pub fn route(mut self, pattern: &str, methods: Methods<S>) -> Router<S> {
        check_pattern(pattern);
        for (method, build, streamed) in methods.0 {
            self.routes.push(Route { method, pattern: pattern.to_string(), build, wraps: Vec::new(), streamed });
        }
        self
    }

    /// Adds the routes of `other` with `prefix` in front of their patterns.
    /// Its `/` becomes `prefix` itself. Its middleware only sees its routes.
    ///
    /// # Panics
    ///
    /// If the prefix is not valid, or if `other` has something that would do
    /// nothing here: middleware without a route, `on_error`, or
    /// `before_body`.
    pub fn nest(mut self, prefix: &str, other: Router<S>) -> Router<S> {
        if !prefix.is_empty() {
            check_pattern(prefix);
            assert!(!prefix.ends_with('/'), "the prefix {prefix:?} ends with a slash");
        }
        assert!(
            other.layers.is_empty() || !other.routes.is_empty(),
            "a router with middleware and no routes is nested or merged: its middleware would see nothing; \
             call `layer` on the outer router"
        );
        assert!(other.on_error.is_none(), "`on_error` of a nested router would do nothing: call it on the outer one");
        assert!(other.before_body.is_none(), "`before_body` of a nested router would do nothing: call it on the outer one");
        for mut route in other.routes {
            if route.pattern == "/" && !prefix.is_empty() {
                route.pattern.clear();
            }
            route.pattern.insert_str(0, prefix);
            route.wraps.extend(other.layers.iter().cloned());
            self.routes.push(route);
        }
        self.checks.extend(other.checks);
        self
    }

    /// Adds the routes of `other`. Its middleware only sees its routes.
    pub fn merge(self, other: Router<S>) -> Router<S> {
        self.nest("", other)
    }

    /// Adds a `tower` middleware around the whole application, 404s included.
    /// The one that is added last sees a request first.
    pub fn layer<L, B>(mut self, layer: L) -> Router<S>
    where
        L: Layer<Next> + Send + Sync + 'static,
        L::Service: Service<Request, Response = Response<B>> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Error: Into<BoxError>,
        <L::Service as Service<Request>>::Future: Send,
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        self.layers.push(wrap(layer));
        self
    }

    /// Adds a `tower` middleware around each route added so far, and none that
    /// is added later.
    ///
    /// # Panics
    ///
    /// If there is no route yet: it would protect nothing.
    pub fn route_layer<L, B>(mut self, layer: L) -> Router<S>
    where
        L: Layer<Next> + Send + Sync + 'static,
        L::Service: Service<Request, Response = Response<B>> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Error: Into<BoxError>,
        <L::Service as Service<Request>>::Future: Send,
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        assert!(
            !self.routes.is_empty(),
            "`route_layer` comes before any route, so its middleware would see nothing: \
             call it after the routes, or use `layer`"
        );
        let wrap = wrap(layer);
        self.routes.iter_mut().for_each(|it| it.wraps.push(wrap.clone()));
        self
    }

    /// Makes the response of every error: those of handlers and arguments,
    /// 404, 405, and requests that the server refuses. Without it, they are
    /// `application/problem+json`. The cause of an error is logged before.
    ///
    /// An application has one: a router that is nested cannot have its own.
    pub fn on_error<R: IntoResponse>(
        mut self,
        response: impl Fn(&AppError) -> R + Send + Sync + 'static,
    ) -> Router<S> {
        self.on_error = Some(Arc::new(move |error| response(error).into_response()));
        self
    }

    /// Asks `rule` about each request that has a body, before the body is read:
    /// with its error, the client gets that answer, and the connection ends.
    ///
    /// It saves the memory and the time for bodies that would be refused
    /// anyway. **It does not take the place of middleware**: it does not see a
    /// request without a body, nor what a handler needs. All its answers have to
    /// come in `Config::request_timeout`.
    ///
    /// ```
    /// use ironwire_web::{AppError, Request, Router, StatusCode, header};
    ///
    /// let router: Router = Router::new().before_body(async |_, request: Request<()>| {
    ///     let known = request.headers().contains_key(header::AUTHORIZATION);
    ///     if known { Ok(()) } else { Err(AppError::new(StatusCode::UNAUTHORIZED)) }
    /// });
    /// ```
    ///
    /// # Panics
    ///
    /// If there is one already.
    pub fn before_body<F>(mut self, rule: impl Fn(S, Request<()>) -> F + Send + Sync + 'static) -> Router<S>
    where
        F: Future<Output = Result<(), AppError>> + Send + 'static,
    {
        assert!(self.before_body.is_none(), "an application has one `before_body`");
        self.before_body = Some(Arc::new(move |state, request| Box::pin(rule(state, request))));
        self
    }

    /// Makes `GET /ready` answer 503 when `check` fails or takes over 2 s. The
    /// client does not see the error, the log does. All who ask within a second share one answer.
    pub fn ready_check<F, E>(mut self, check: impl Fn(S) -> F + Send + Sync + 'static) -> Router<S>
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<BoxError>,
    {
        self.checks.push(Arc::new(move |state| {
            let checked = check(state);
            Box::pin(async move { checked.await.map_err(Into::into) })
        }));
        self
    }

    /// The application, with its state.
    ///
    /// # Panics
    ///
    /// If two routes with the same method match the same paths.
    pub fn with_state(mut self, state: S) -> App {
        let own = |pattern: &str, endpoint: Arc<dyn Endpoint>| Route {
            method: Method::GET,
            pattern: pattern.to_string(),
            build: Arc::new(move |_: &S| endpoint.clone()),
            wraps: Vec::new(),
            streamed: None,
        };
        let has = |pattern| self.routes.iter().any(|it| it.pattern == pattern && it.method == Method::GET);
        let (health, ready) = (!has("/health"), !has("/ready"));
        if health {
            self.routes.push(own("/health", Arc::new(Health)));
        }
        if ready {
            let checks = self.checks.into_iter().map(|check| {
                let state = state.clone();
                Box::new(move || check(state.clone())) as Box<dyn Fn() -> Checked + Send + Sync>
            });
            self.routes.push(own("/ready", Arc::new(Ready { checks: Arc::new(checks.collect()), last: Fresh::default() })));
        }

        // The first route of a table that matches wins, so those with a fixed
        // segment go before those with a parameter there.
        let shape = |it: &Route<S>| -> Vec<(bool, String)> {
            let segments = it.pattern.split('/');
            segments.map(|it| if it.starts_with(':') { (true, String::new()) } else { (false, it.into()) }).collect()
        };
        self.routes.sort_by_cached_key(|it| (shape(it), it.method.to_string()));
        for pair in self.routes.windows(2) {
            assert!(
                pair[0].method != pair[1].method || shape(&pair[0]) != shape(&pair[1]),
                "two routes for {} {}{}",
                pair[1].method,
                pair[0].pattern,
                if pair[0].pattern == pair[1].pattern { String::new() } else { format!(" and {}", pair[1].pattern) },
            );
        }

        let mut methods: Vec<Method> = Vec::new();
        for route in &self.routes {
            if !methods.contains(&route.method) {
                methods.push(route.method.clone());
            }
        }
        let table: Vec<String> = self.routes.iter().map(|it| format!("{} {}", it.method, it.pattern)).collect();
        let streamed: Vec<_> = self.routes.iter().map(|it| it.streamed).collect();
        let routes = self.routes.into_iter().map(|route| {
            let endpoint = route.wraps.iter().fold((route.build)(&state), |inner, wrap| wrap(inner));
            (Pattern(route.pattern.into()), endpoint)
        });
        let has_streams = streamed.iter().any(Option::is_some);
        let routes =
            Arc::new(Routes { table: RouteTable::new(table.join("\n")), routes: routes.collect(), methods, streamed });
        let streams = has_streams.then(|| routes.clone());
        let entry = self.layers.iter().fold(routes as Arc<dyn Endpoint>, |inner, wrap| wrap(inner));
        let before_body = self.before_body.map(|rule| -> BeforeBody { Arc::new(move |it| rule(state.clone(), it)) });
        App { entry, on_error: self.on_error, before_body, streams }
    }
}

fn check_pattern(pattern: &str) {
    assert!(pattern.starts_with('/'), "the pattern {pattern:?} does not start with a slash");
    assert!(
        pattern.bytes().all(|it| it.is_ascii_graphic() && !b"?#{}*".contains(&it)),
        "the pattern {pattern:?} has a character that it cannot have; a parameter is one whole part between slashes, \
         and is written `/users/:id`; there is no pattern for the rest of a path"
    );
    let mut names: Vec<&str> = pattern.split('/').filter_map(|it| it.strip_prefix(':')).collect();
    let is_name = |it: &&str| !it.is_empty() && it.bytes().all(|it| it.is_ascii_alphanumeric() || it == b'_');
    assert!(names.iter().all(is_name), "a parameter of {pattern:?} has no valid name");
    let count = names.len();
    names.sort();
    names.dedup();
    assert!(names.len() == count, "two parameters of {pattern:?} have the same name");
}

/// An application: what a `Server` serves.
#[derive(Clone)]
pub struct App {
    pub(crate) entry: Arc<dyn Endpoint>,
    pub(crate) on_error: Option<OnError>,
    pub(crate) before_body: Option<BeforeBody>,
    /// If any of them is streamed.
    streams: Option<Arc<Routes>>,
}

impl App {
    /// How long the handler of this request has, if it takes the body as a stream.
    #[cfg_attr(not(feature = "http2"), allow(dead_code))]
    pub(crate) fn streamed(&self, method: &Method, path: &str) -> Option<Duration> {
        let routes = self.streams.as_ref()?;
        match routes.find(method, path) {
            Dispatch::Found { route, .. } => routes.streamed[route],
            _ => None,
        }
    }
}

/// Finds the route of a request, with `router::dispatch_indexed`.
struct Routes {
    table: RouteTable,
    /// In the order of the table.
    routes: Vec<(Pattern, Arc<dyn Endpoint>)>,
    methods: Vec<Method>,
    streamed: Vec<Option<Duration>>,
}

impl Routes {
    fn find(&self, method: &Method, path: &str) -> Dispatch<'_> {
        let find = |method: &Method| self.table.dispatch(method.as_str().as_bytes(), path.as_bytes());
        match find(method) {
            Dispatch::MethodNotAllowed if method == Method::HEAD => find(&Method::GET),
            it => it,
        }
    }

    /// 405 has to say which methods the path has.
    fn method_not_allowed(&self, path: &str) -> AppError {
        let all = self.methods.iter().chain([&Method::HEAD]);
        let has = |it: &&Method| matches!(self.find(it, path), Dispatch::Found { .. });
        let mut names: Vec<&str> = all.filter(has).map(Method::as_str).collect();
        names.sort();
        names.dedup();
        let allow = HeaderValue::try_from(names.join(", ")).expect("a method is a token");
        AppError::new(StatusCode::METHOD_NOT_ALLOWED).with_header(header::ALLOW, allow)
    }
}

/// Whether RFC 9110 or RFC 5789 defines the method.
fn is_known(method: &Method) -> bool {
    [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::CONNECT,
        Method::TRACE,
    ]
    .contains(method)
}

impl Endpoint for Routes {
    fn call(self: Arc<Self>, mut request: Request) -> Answer {
        let error = match self.find(request.method(), request.uri().path()) {
            Dispatch::Found { route, .. } => {
                let (pattern, endpoint) = &self.routes[route];
                if let Some(name) = request.extensions().get::<RouteName>() {
                    name.set(&pattern.0);
                }
                request.extensions_mut().insert(pattern.clone());
                return endpoint.clone().call(request);
            }
            // RFC 9110, section 9.1.
            _ if !is_known(request.method()) && !self.methods.contains(request.method()) => {
                AppError::new(StatusCode::NOT_IMPLEMENTED)
            }
            Dispatch::MethodNotAllowed => self.method_not_allowed(request.uri().path()),
            Dispatch::NotFound => AppError::not_found(),
        };
        let context = request.extensions().get();
        Box::pin(std::future::ready(settle(error.into_response(), context)))
    }
}

struct Health;

impl Endpoint for Health {
    fn call(self: Arc<Self>, _: Request) -> Answer {
        Box::pin(std::future::ready(status(StatusCode::OK, "ok")))
    }
}

struct Ready {
    checks: Arc<Vec<Box<dyn Fn() -> Checked + Send + Sync>>>,
    last: Fresh<bool>,
}

impl Ready {
    fn is_ready(&self) -> impl Future<Output = bool> + Send + use<> {
        let checks = self.checks.clone();
        async move {
            for check in &*checks {
                let error = match tokio::time::timeout(Duration::from_secs(2), check()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(error)) => error,
                    Err(elapsed) => elapsed.into(),
                };
                tracing::warn!(error = %error, "not ready");
                return false;
            }
            true
        }
    }
}

fn status(code: StatusCode, text: &'static str) -> Response {
    (code, Json(std::collections::BTreeMap::from([("status", text)]))).into_response()
}

impl Endpoint for Ready {
    fn call(self: Arc<Self>, request: Request) -> Answer {
        let stopping = request.extensions().get().is_some_and(Context::is_stopping);
        Box::pin(async move {
            if stopping {
                return status(StatusCode::SERVICE_UNAVAILABLE, "stopping");
            }
            match self.last.get(false, || self.is_ready()).await {
                true => status(StatusCode::OK, "ok"),
                false => status(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            }
        })
    }
}

/// What a middleware calls to go on with a request.
#[derive(Clone)]
pub struct Next(Arc<dyn Endpoint>);

impl<B> Service<Request<B>> for Next
where
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut std::task::Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let answer = self.0.clone().call(request.map(Body::new));
        Box::pin(async move { Ok(answer.await) })
    }
}

fn wrap<L, B>(layer: L) -> Wrap
where
    L: Layer<Next> + Send + Sync + 'static,
    L::Service: Service<Request, Response = Response<B>> + Clone + Send + Sync + 'static,
    <L::Service as Service<Request>>::Error: Into<BoxError>,
    <L::Service as Service<Request>>::Future: Send,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    Arc::new(move |inner| Arc::new(Layered(layer.layer(Next(inner)))))
}

struct Layered<T>(T);

impl<T, B> Endpoint for Layered<T>
where
    T: Service<Request, Response = Response<B>> + Clone + Send + Sync + 'static,
    T::Error: Into<BoxError>,
    T::Future: Send,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    fn call(self: Arc<Self>, request: Request) -> Answer {
        let mut service = self.0.clone();
        Box::pin(async move {
            let context = request.extensions().get().cloned();
            let result = async {
                poll_fn(|cx| service.poll_ready(cx)).await?;
                service.call(request).await
            };
            match result.await {
                // A middleware can answer with an error of its own.
                Ok(response) => settle(response.map(Body::new), context.as_ref()),
                Err(error) => settle(AppError::internal(error).into_response(), context.as_ref()),
            }
        })
    }
}
