//! Routes with their description.

use crate::describe::{DescribeAnswer, DescribeArgument, Operation};
use crate::document::{self, Document, Info};
use ironwire_web::{FromRequest, Handler, Method, Request, Response, Router, StatusCode};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// A handler whose arguments are all `DescribeArgument` and whose result is
/// `DescribeAnswer`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a handler that can be described",
    label = "cannot be described",
    note = "its arguments have to be `FromRequest` and `DescribeArgument`, and its result `DescribeAnswer`: \
            write `(StatusCode, Json<Item>)` instead of `impl IntoResponse`, and derive `JsonSchema` for `Item`"
)]
pub trait Documented<A, S>: Handler<A, S> {
    fn describe(operation: &mut Operation<'_>);
}

macro_rules! documented {
    ($($argument:ident)*) => {
        impl<F, R, T, S, $($argument),*> Documented<($($argument,)*), S> for F
        where
            F: Fn($($argument),*) -> R + Send + Sync + 'static,
            R: Future<Output = T> + Send,
            T: ironwire_web::IntoResponse + DescribeAnswer,
            S: Send + Sync,
            $($argument: FromRequest<S> + DescribeArgument + Send,)*
        {
            fn describe(operation: &mut Operation<'_>) {
                $($argument::describe(operation);)*
                T::describe(operation);
            }
        }
    };
}

documented!();
documented!(A1);
documented!(A1 A2);
documented!(A1 A2 A3);
documented!(A1 A2 A3 A4);
documented!(A1 A2 A3 A4 A5);
documented!(A1 A2 A3 A4 A5 A6);
documented!(A1 A2 A3 A4 A5 A6 A7);
documented!(A1 A2 A3 A4 A5 A6 A7 A8);

/// What was answered and is not in the document.
pub(crate) type Mismatches = Arc<Mutex<BTreeSet<String>>>;

/// What the handlers of a route compare their answers to. Known once the document is.
pub(crate) struct Expected {
    pub route: String,
    pub statuses: Vec<StatusCode>,
    pub mismatches: Mismatches,
}

/// A handler that notes an answer which is not in the document.
struct Watched<H> {
    handler: H,
    expected: Arc<OnceLock<Expected>>,
}

impl<A, S: Sync, H: Handler<A, S>> Handler<A, S> for Watched<H> {
    async fn call(&self, request: Request, state: &S) -> Response {
        let response = self.handler.call(request, state).await;
        let status = response.status();
        // An error can come from anywhere, and is in the document as `default`.
        if let Some(it) = self.expected.get()
            && status.as_u16() < 400
            && !it.statuses.contains(&status)
        {
            let text = format!("{} answered {}, which is not in its document", it.route, status.as_u16());
            if it.mismatches.lock().unwrap_or_else(PoisonError::into_inner).insert(text.clone()) {
                tracing::warn!("{text}");
            }
        }
        response
    }
}

/// What the developer says about a handler.
#[derive(Default)]
pub(crate) struct Notes {
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub statuses: Vec<StatusCode>,
    pub errors: Vec<(StatusCode, String)>,
    pub security: Vec<(String, Vec<String>)>,
}

pub(crate) struct Described {
    pub method: Method,
    pub pattern: String,
    pub notes: Notes,
    pub describe: fn(&mut Operation<'_>),
    pub expected: Arc<OnceLock<Expected>>,
}

/// The handlers of one path, by method. `summary` and all else that describes is
/// about the handler before it.
#[must_use = "it is for `Api::route`"]
pub struct Methods<S> {
    inner: Option<ironwire_web::Methods<S>>,
    all: Vec<Described>,
}

macro_rules! methods {
    ($($name:ident $method:ident)*) => {
        $(
            #[doc = concat!("Answers `", stringify!($method), "` with `handler`.")]
            pub fn $name<A: 'static, S: Clone + Send + Sync + 'static>(handler: impl Documented<A, S>) -> Methods<S> {
                on(Method::$method, handler)
            }
        )*
        impl<S: Clone + Send + Sync + 'static> Methods<S> {
            $(
                #[doc = concat!("Also answers `", stringify!($method), "`, with `handler`.")]
                pub fn $name<A: 'static>(self, handler: impl Documented<A, S>) -> Methods<S> {
                    self.on(Method::$method, handler)
                }
            )*
        }
    };
}

methods! { get GET post POST put PUT patch PATCH delete DELETE }

/// Answers `method` with `handler`.
///
/// # Panics
///
/// If OpenAPI does not know the method.
pub fn on<A: 'static, S: Clone + Send + Sync + 'static>(method: Method, handler: impl Documented<A, S>) -> Methods<S> {
    Methods { inner: None, all: Vec::new() }.on(method, handler)
}

fn describe_of<A, S, H: Documented<A, S>>(_: &H) -> fn(&mut Operation<'_>) {
    H::describe
}

impl<S: Clone + Send + Sync + 'static> Methods<S> {
    /// Also answers `method`, with `handler`.
    ///
    /// # Panics
    ///
    /// If OpenAPI does not know the method.
    pub fn on<A: 'static>(mut self, method: Method, handler: impl Documented<A, S>) -> Methods<S> {
        let known = ["GET", "PUT", "POST", "DELETE", "OPTIONS", "HEAD", "PATCH", "TRACE"];
        assert!(known.contains(&method.as_str()), "an OpenAPI document cannot have the method {method}");
        let expected = Arc::new(OnceLock::new());
        let describe = describe_of(&handler);
        let watched = Watched { handler, expected: expected.clone() };
        self.inner = Some(match self.inner {
            Some(it) => it.on(method.clone(), watched),
            None => ironwire_web::on(method.clone(), watched),
        });
        self.all.push(Described { method, pattern: String::new(), notes: Notes::default(), describe, expected });
        self
    }

    fn note(mut self, change: impl FnOnce(&mut Notes)) -> Methods<S> {
        change(&mut self.all.last_mut().expect("it begins with a handler").notes);
        self
    }

    /// What it does, in a few words.
    pub fn summary(self, text: &str) -> Methods<S> {
        self.note(|it| it.summary = Some(text.to_string()))
    }

    /// What it does, at length. It can be CommonMark.
    pub fn description(self, text: &str) -> Methods<S> {
        self.note(|it| it.description = Some(text.to_string()))
    }

    /// Puts it in a group.
    pub fn tag(self, name: &str) -> Methods<S> {
        self.note(|it| it.tags.push(name.to_string()))
    }

    /// Says with which status it answers if all is well, for a handler that gives a
    /// `StatusCode`. Call it again for one more.
    pub fn status(self, status: StatusCode) -> Methods<S> {
        self.note(|it| it.statuses.push(status))
    }

    /// Says when it answers with an error of this status.
    pub fn error(self, status: StatusCode, when: &str) -> Methods<S> {
        self.note(|it| it.errors.push((status, when.to_string())))
    }

    /// Says that it needs what `Api::security` describes by this name, for what
    /// middleware asks for. Scopes and roles are only text here: this checks nothing.
    pub fn secured(self, scheme: &str, scopes: &[&str]) -> Methods<S> {
        let scopes = scopes.iter().map(|it| it.to_string()).collect();
        self.note(|it| it.security.push((scheme.to_string(), scopes)))
    }
}

/// A `Router` that also describes its routes.
pub struct Api<S = ()> {
    router: Router<S>,
    all: Vec<Described>,
}

impl<S: Clone + Send + Sync + 'static> Default for Api<S> {
    fn default() -> Api<S> {
        Api::new()
    }
}

impl<S: Clone + Send + Sync + 'static> Api<S> {
    pub fn new() -> Api<S> {
        Api { router: Router::new(), all: Vec::new() }
    }

    /// As `Router::route`.
    ///
    /// # Panics
    ///
    /// If the pattern is not valid.
    pub fn route(mut self, pattern: &str, methods: Methods<S>) -> Api<S> {
        self.router = self.router.route(pattern, methods.inner.expect("it begins with a handler"));
        self.all.extend(methods.all.into_iter().map(|it| Described { pattern: pattern.to_string(), ..it }));
        self
    }

    /// As `Router::nest`: adds the routes of `other`, with `prefix` in front.
    ///
    /// # Panics
    ///
    /// As `Router::nest` does.
    pub fn nest(mut self, prefix: &str, other: Api<S>) -> Api<S> {
        self.router = self.router.nest(prefix, other.router);
        self.all.extend(other.all.into_iter().map(|it| {
            let own = if it.pattern == "/" && !prefix.is_empty() { "" } else { &it.pattern };
            Described { pattern: format!("{prefix}{own}"), ..it }
        }));
        self
    }

    /// Adds the routes of `other`.
    pub fn merge(self, other: Api<S>) -> Api<S> {
        self.nest("", other)
    }

    /// Changes the `Router`, such as with `route_layer`. A route that is added here
    /// is not in the document.
    pub fn with(mut self, change: impl FnOnce(Router<S>) -> Router<S>) -> Api<S> {
        self.router = change(self.router);
        self
    }

    /// The routes, and their document.
    ///
    /// # Panics
    ///
    /// If the document would be wrong: a handler that gives a `StatusCode` and no
    /// `status`, or a `status` for one that always answers 200; a `Path` that does
    /// not fit its pattern; or a path that names its parameters in two ways.
    pub fn build(self, info: Info) -> (Router<S>, Document) {
        (self.router, document::build(info, self.all))
    }
}
