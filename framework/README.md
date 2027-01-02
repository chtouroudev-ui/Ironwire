# framework

Rust code that uses Ironwire's proven crates through the shared library of
`ffi/`. **Unproven**, all of it: see `docs/trust.md`.

It is an integration demo of the third research question: can a backend that is
pleasant to write be built on the proven parts? The core decides where a request
ends, which route it goes to, whether the connection stays open and what may be
in the head of a response. Everything else here is ordinary Rust, on Tokio, with
the crates that it depends on. None of it has had an outside review, and it has
no release of its own yet. What has to be kept by hand between the two is in
[ffi/README.md](../ffi/README.md#rules-kept-by-hand).

**To begin, follow [docs/getting-started.md](../docs/getting-started.md).** In
short, from the repository root, once the core is built (`scripts/build-core.sh`):

    scripts/new-app.sh ../notes && cd ../notes
    docker compose up --wait db && set -a && . ./.env && set +a
    cargo test && cargo run

## Modules

| Crate | What it is for |
|---|---|
| `ironwire-core` | safe Rust calls to the proven crates |
| `ironwire-web` | server, routes, typed arguments, validation, middleware, errors, health checks; limits on memory, slow clients and connections of one address; safe headers for browsers; HTTPS, HTTP/2 and, as an experiment, HTTP/3, if you ask for them |
| `ironwire-data` | PostgreSQL with SeaORM and SQLx: pool, repositories, transactions, migrations; the same with SQLite, in one file, for one instance |
| `ironwire-mongo` | MongoDB with the official driver: repositories, filters in which a value is only a value, transactions |
| `ironwire-search` | full text search with OpenSearch or Elasticsearch: what somebody typed is only words, and a result is whole or an error |
| `ironwire-security` | access tokens (JWT, or checked by their issuer), roles and scopes, sign-in and sign-out with OpenID Connect at one or several providers, tested with Keycloak, where a sign-in keeps nothing until it is finished and one client cannot hold it up for the others, access tokens of users that renew themselves, once for all requests that need them, sessions in memory, in PostgreSQL or in Redis, CORS; **no outside security review** |
| `ironwire-ldap` | sign-in with the users and groups of an LDAP directory; **no outside security review** |
| `ironwire-client` | HTTP calls to other services: time limits, retries, a circuit breaker |
| `ironwire-limits` | so many requests for each address, user or key, counted by one instance or by all in Redis |
| `ironwire-idempotency` | requests that count once however often they are sent, with PostgreSQL |
| `ironwire-audit` | who changed what and when, in the transaction of the change, in a log that shows whether somebody has changed it |
| `ironwire-tenants` | several customers in one application: PostgreSQL itself leaves out the rows of others, and each customer has keys of its own in the other modules; **no outside security review** |
| `ironwire-mcp` | handlers as tools for AI assistants (MCP), with the rights of the user who signed in and limits; tools that change something are off unless you turn them on; **no outside security review** |
| `ironwire-messaging` | events between services with NATS JetStream, RabbitMQ or Kafka: none lost, none applied twice, and one that is too long does not hold up the others |
| `ironwire-files` | files that clients send: read as they arrive, with limits, checked by their content, on a disk or in S3, with links that end |
| `ironwire-mail` | e-mail over SMTP, encrypted; text of a client makes no other header or recipient |
| `ironwire-sse` | server-sent events: a page that has lost its connection goes on where it was, at any instance with Redis |
| `ironwire-websocket` | WebSocket, with limits of size and time; pages of other sites are refused |
| `ironwire-telemetry` | traces, metrics and logs with OpenTelemetry, and a warning if something may leak |
| `ironwire-heap` | which function holds the memory of a program, with jemalloc |
| `ironwire-openapi` | an OpenAPI document and a page to read it, made from the routes and types |
| `ironwire-html` | pages from templates that are checked when they are compiled, where text of a client stays text; forms |
| `ironwire-graphql` | GraphQL, with limits on what a query can cost |
| `ironwire-grpc` | gRPC services on the HTTP/2 of `ironwire-web`, next to its routes, and calls to others |
| `ironwire-saga` | work of several steps in several services, with an undo for each step |
| `ironwire-jobs` | jobs at certain times, each on one of several instances, with PostgreSQL |
| `ironwire-batch` | long work in small parts, such as an import: each part counts once, and after a crash it goes on where it stopped |
| `ironwire-config` | settings from files, with profiles, below the environment |
| `ironwire-manage` | health in detail, information and metrics, on an address of their own |
| `ironwire-board` | a program: the health and the version of all applications on one page, with links to Grafana |
| `ironwire-cache` | values in memory, with limits, each loaded once however many ask |
| `ironwire-redis` | Redis: a connection that comes back by itself, and a cache that all instances share |
| `ironwire-test` | a client that tests an application without a network |

What there is for each starter of Spring Boot, and what is planned:
[the table in the roadmap](../ROADMAP.md#modules-of-spring-boot). How each
module was tested, and what it relies on: [docs/trust.md](../docs/trust.md).

Beside the modules:

- `starter`: what `scripts/new-app.sh` makes a new application of.
- [`examples/recipes`](examples/recipes/README.md): **one small, whole, tested application for each task, to copy
  from.** Language models find them through [`llms.txt`](../llms.txt).
- `examples/crud`: a sample application, see [below](#the-sample-application).
  [`examples/expenses`](examples/expenses/README.md): shared expenses of friends, with pages, a sign-in and tests, and what it has shown that is missing here.
  `examples/soak`: an application and its clients that run for weeks, see
  [docs/soak.md](../docs/soak.md).
  `examples/shop`: two services that call each other and share events, see
  [Two services](#two-services). `examples/bench-crud`: the service of
  `bench/crud/SPEC.md`, to compare with other stacks.
- `ironwire-core/examples`: a Tokio server and a load generator that only serve
  to test `ironwire-core`.

## An application

```rust
use ironwire_web::{AppError, Config, Json, Path, Router, Server, State, get};

#[derive(Clone)]
struct App { greeting: &'static str }

async fn greet(State(app): State<App>, Path(name): Path<String>) -> Result<Json<String>, AppError> {
    Ok(Json(format!("{} {name}", app.greeting)))
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let app = Router::new().route("/greet/:name", get(greet)).with_state(App { greeting: "Hello" });
    Server::new(app, Config::from_env()?).run().await
}
```

- **Arguments** of a handler: `State`, `Path`, `Query`, `Json`, `Valid`
  (checks the rules of a type, and lists every field that breaks one),
  `Bytes`, `String`, `HeaderMap`, `RequestId` and others. One that does not
  fit is a 400, 413, 415 or 422 before the handler runs.
  Do not take a `#[serde(untagged)]` enum that has itself inside from strangers: if its variants share a field, `serde` needs twice as
  long for each level, and no time limit stops it.
- **Errors** are `application/problem+json` (RFC 9457). Any error that a
  handler returns with `?` is a 500 whose cause is logged and never sent.
  `Router::on_error` changes the format of all of them.
- **Middleware** is any `tower` layer, such as those of `tower-http`:
  `layer` around the application, `route_layer` around the routes that are there
  already. One that would see no request, such as a `route_layer` before the first
  route, is a panic at the start.
- **Memory**: a handler runs once the whole body is there, unless its route is
  [`streamed`](#files-from-clients). One body can have
  `MAX_BODY_BYTES` (413 above it) and all of them together `MAX_BODIES_BYTES`, from
  when their bytes arrive until their request is answered (503 above it, and the
  connection ends). The first 8 KiB of each do not count, so short requests go on
  while long ones have filled it. **The most that requests can take** is twice
  `MAX_BODIES_BYTES`, since buffers grow in steps, and 45 KiB for each connection
  (measured): with the defaults, 128 MiB and, with 10,000 connections, 440 MiB.
  Lower `MAX_CONNECTIONS` on a small machine. Middleware runs after the body has arrived. To refuse a request before, use
  `Router::before_body`, next to the middleware and not in its place:

  ```rust
  .before_body(async |auth: Auth, request: Request<()>| {
      auth.authenticate(request.method(), request.headers(), request.extensions()).await.map(drop)
  })
  ```
- **Slow clients**: a new connection has `FIRST_REQUEST_TIMEOUT_SECONDS` to begin a
  request. A body that falls `UPLOAD_GRACE_SECONDS` behind `MIN_UPLOAD_RATE` is a
  408, and the connection ends. A client that keeps to that rate can still hold its
  place until `READ_TIMEOUT_SECONDS`.
- **One client with many connections**: `MAX_CONNECTIONS_PER_ADDRESS` counts each
  IPv4 address, and each /64 network of IPv6; more are closed at once, with a line
  in the log once a minute. **Behind a proxy, all have its address**: set it to 0
  there, and let the proxy limit its clients.
- **`SafeHeaders`** is a layer that adds `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY`, `Content-Security-Policy: frame-ancestors 'none'`, and
  `Cache-Control: no-store` if the request has an `Authorization` or a `Cookie` or
  the response a `Set-Cookie`. What a handler sets itself stays. The starter has it.
- `GET /health` and `GET /ready` are there, `ready_check` adds a check, which is
  made once a second at most, however many ask. Every
  response has an `X-Request-Id`, which is also in each line of the log.
- **Settings** come from the environment (`Config`): `HOST` (127.0.0.1),
  `PORT` (8080), `MAX_BODY_BYTES` (256 KiB), `MAX_BODIES_BYTES` (64 MiB),
  `MIN_UPLOAD_RATE` (1,024 bytes per second; 0 is none), `UPLOAD_GRACE_SECONDS` (5),
  `MAX_CONNECTIONS` (10,000), `MAX_CONNECTIONS_PER_ADDRESS` (1,000; 0 is no limit),
  `FIRST_REQUEST_TIMEOUT_SECONDS` (10),
  `IDLE_TIMEOUT_SECONDS` (60), `READ_TIMEOUT_SECONDS`,
  `REQUEST_TIMEOUT_SECONDS` and `WRITE_TIMEOUT_SECONDS` (30),
  `SHUTDOWN_DELAY_SECONDS` (0), `SHUTDOWN_TIMEOUT_SECONDS` (30),
  `ACCESS_LOG` (true). `RUST_LOG` and `LOG_FORMAT=json` set the log.
  `ironwire_web::settings` reads those of your own. The next section has files for them.
- SIGTERM stops it: requests in flight are answered first.

A test talks to the same connection code through a pipe in memory:

```rust
let client = ironwire_test::TestClient::new(app);
assert_eq!(client.get("/greet/you").send().await.json::<String>(), "Hello you");
```

What it does not do: TLS, HTTP/2 and HTTP/3 unless you ask for them (the next sections),
and request bodies as a stream, since the proven connection machine only
answers complete requests. A connection ends after 1,000
requests, for the same reason. `docs/benchmarks.md` has its speed.

## HTTPS

**Put a proxy in front** that does HTTPS, as [`deploy/`](../deploy) does with Caddy: it gets
certificates by itself and speaks HTTP/2. Where there is no place for one, the feature `tls`
of `ironwire-web` lets the server do it, with [rustls](https://crates.io/crates/rustls) (0.23.49,
through `tokio-rustls` 0.26.6). Without the feature, nothing of it is compiled.

```rust
let config = Config::from_env()?;
match TlsConfig::from_env()? {
    Some(tls) => Server::with_tls(app, config, &tls)?.run().await,
    None => Server::new(app, config).run().await,
}
```

- `TLS_CERT_FILE` and `TLS_KEY_FILE` are files of PEM: the certificate with those above it, and
  its key. The server does not start if one is missing or bad, or if they do not belong together.
  The key is never in a log or an error. Let only the server read its file.
- The server looks at the files each `TLS_RELOAD_SECONDS` (60). A renewed certificate is for new
  connections, and those that are open go on. If the new files are not good, that is an error in
  the log, and the last good ones stay in use, **also once they have expired**.
  Write the new files under other names and rename them into place: a look in the middle of a
  write can take a chain without its upper certificates, until the next look.
- TLS 1.3 and 1.2, and HTTP/1.1; for HTTP/2, see [below](#http2).
- A handshake has `TLS_HANDSHAKE_TIMEOUT_SECONDS` (10) and counts as a connection: for
  `MAX_CONNECTIONS`, and for those of its address. A slow one holds up no other.
- `HTTP_PORT` is a second port that only sends browsers to `APP_URL`, with a 308, whatever the
  request says about its host. Without it, plain HTTP gets no answer.
- `HSTS_SECONDS` (0: off) tells browsers to use nothing but HTTPS with this name, on every port,
  for that long. **There is no way back before the time is over**: begin with 3600.
- Set `APP_URL` to `https://…`: the sessions of `ironwire-security` read it too, and their cookie
  is then `Secure`. WebSocket works as it does without encryption, and a page of the same host
  has to come with HTTPS too.

It does not do: getting certificates (ACME), so something else has to renew the files; more than
one certificate; certificates of clients; answers about revoked certificates (OCSP); the
address of `ironwire-manage`, which stays HTTP. It costs about a quarter more processor time for
a request on an open connection, five times as much or more for a new one, and 8 KiB more memory
for one that waits; see [`docs/benchmarks.md`](../docs/benchmarks.md#2026-12-23-https-in-ironwire-web). Nothing of it is proven, and it had no outside
security review.

## Files of settings

`ironwire-config` reads settings from files of TOML, below those of the environment, with
`toml` (1.2.3 of 2026-11-25). An application without this crate compiles none of it.

```rust
let settings = Settings::from_env(&["DATABASE_URL"])?;      // the names of the secrets
let config = Config::from_variables(settings.variables())?;
let data = DataConfig::from_variables(settings.variables())?;
let page_size = settings.optional("PAGE_SIZE")?.unwrap_or(50);
settings.check_unused()?;
```

```toml
# config.toml: a setting has the name of its variable, and a table the first part of it
max_body_bytes = 1048576
stock.url = "http://stock:8080"         # STOCK_URL
```

- **Which value counts**: that of the environment; then of `config.<profile>.toml` for
  each profile in `PROFILES` (`prod,eu`), the last one first; then of `config.toml`. They
  are in `CONFIG_DIR`, or else where the application is started.
- **A mistake stops the start**: a profile without a file, a name that is there twice, and,
  with `check_unused`, a name that nobody reads.
- **Secrets**: a file that has one of those names is an error. `DATABASE_URL_FILE` can name
  a file with only the value, as Docker and Kubernetes make them.
- **No error shows a value.** `settings.origins()` says where each came from.

What it does not do: read a file again while the application runs, or fetch settings from
a server. `RUST_LOG`, `LOG_FORMAT` and `OTEL_...` only work as variables; `check_unused`
finds them in a file. A secret that you do not name is not found. `examples/crud` uses it.

## A document of the API

`ironwire-openapi` makes an OpenAPI 3.1 document from the routes and from the types
in the signatures of their handlers, with schemas by `schemars` (1.2.3 of 2026-10-12).
It is a crate of its own: an application without it compiles none of that.

```rust
let (router, document) = Api::new()
    .route(
        "/items/:id",
        get(show).summary("One item").error(StatusCode::NOT_FOUND, "There is no such item.")
            .delete(remove).status(StatusCode::NO_CONTENT),
    )
    .build(Info::new("Shop", "1.0"));
let app = router
    .merge(document.json_route("/openapi.json"))    // who may see it is up to you
    .merge(document.page_route("/docs"))
    .with_state(state);
```

- `Api` takes the place of `Router`, with `nest`, `merge`, and `with` for all else,
  such as `api.with(|it| it.route_layer(...))`. A route that it has is in the document.
- **From the types**: parameters, bodies, answers, the errors of the arguments, and
  that somebody has to be signed in (`AuthUser`, with the feature `security`). They
  need `JsonSchema`, so add `schemars` to the application, and an answer has to say
  what it is: `(StatusCode, Json<Item>)`, not `impl IntoResponse`.
- **From you**: the status, if the handler chooses it. `build` panics if it is
  missing, or if a `Path` does not fit its pattern. `document.mismatches()` has the
  answers since the start whose status was not said: let a test look at it.
- **The rules of `Validate` are not in it**, nor what middleware asks for. Say them
  with attributes such as `#[schemars(length(min = 1))]`, and with `secured`.
- Two types with one name, such as the `Model` of two SeaORM entities, become `Model`
  and `Model2`: give them `#[schemars(rename = "Item")]`.
- The page has no script and loads nothing. It cannot send requests; other tools can,
  with the document.

`examples/crud` uses it. Its tests check the document against the schema of OpenAPI
itself, and the answers of an application against the document. `/health` and `/ready`
are not in it, nor are headers of answers.

## GraphQL

`ironwire-graphql` puts [`async-graphql`](https://crates.io/crates/async-graphql) (7.2.1,
January 2026) behind a handler. The client writes the query, so it also says how much work
that is. These limits are on unless you change them:

| Limit | Default |
|---|---|
| fields in each other, `max_depth` | 10 |
| cost, `max_cost`: 1 for each field, or what `#[graphql(complexity = "...")]` says | 200 |
| length of the text, `max_length` | 20,000 bytes |
| operations and fragments of one query | 20 and 100 |
| time, `time_limit` | 20 s |
| the schema, for clients that ask for it, `public_schema` | hidden |

```rust
async fn graphql(State(graph): State<Graph<Query, Mutation>>, user: User, request: GraphRequest) -> Answer {
    graph.run(request.data(user)).await
}

let graph = Graph::new(Query, Mutation).data(db).finish();
let app = Router::new().route("/graphql", post(graphql)).with_state(graph);
```

- Say what a list costs, or 200 of them cost as much as one:
  `#[graphql(complexity = "first as usize * child_complexity")]`, and a `maximum` for `first`.
- An `AppError` of a resolver reaches the client with its detail and its status, as from any
  handler. Of any other error, the client only hears `Internal Server Error`, and the log has
  the rest. `async_graphql::Error::new("...")` is a text for the client. The field that
  failed is missing in the answer, and not `null`, as `async-graphql` does it.
- Fragments in fragments can make a short query endless. That is counted before anything
  walks through them, so it takes no time. All operations and fragments count together, also
  those that are not asked for or not used.
- Only a POST with JSON is read. A page of another site cannot send that with the cookies of
  a user.
- What a user may see is for the resolvers to check: there are no rules by field here. A
  hidden schema is no protection.

It does not do: subscriptions, uploads of files, many queries in one request, queries that
are stored on the server, a page to try queries on, and a schema in parts (federation). For
many items with one `SELECT`, use the `DataLoader` of `async-graphql`; nothing here warns of
a query for each item. Its `LruCache` is of a version with a known fault,
[RUSTSEC-2026-0253](https://rustsec.org/advisories/RUSTSEC-2026-0253), which needs a key that
panics when it is dropped. No text or number does that, and nothing here uses that cache.

## gRPC

`ironwire-grpc` puts the services that [`tonic`](https://crates.io/crates/tonic) (0.14.11, December 2026) makes of a
`.proto` file on the server of `ironwire-web`, next to its other routes. Messages, statuses and streams are those of
`tonic`; its server is not there, since it has none of our limits.
[`examples/grpc`](examples/grpc/src/main.rs) is a whole application with its `build.rs`, and needs no `protoc`.

```rust
let services = Grpc::new().service(StockServer::new(stock)).signed_in(&auth).health(async || db.ping().await);
let app = Router::new().route("/", get(home)).merge(services.into_router()).with_state(state);
Server::with_tls(app, Config::from_env()?, &tls)?.run().await
```

| Limit | Default | More than that is |
|---|---|---|
| one message, `max_message` | 256 KiB | `RESOURCE_EXHAUSTED`, before there is memory for it |
| the time for one message to arrive, `message_timeout` | 10 s | `DEADLINE_EXCEEDED` |
| a whole call, `longest_call`, or what the client says in `grpc-timeout` if that is less | 30 s | `DEADLINE_EXCEEDED` |
| messages in memory, all calls together, and half of it for one address: `MAX_BODIES_BYTES` of `ironwire-web` | 64 MiB | `UNAVAILABLE` |
| calls of one connection at once: `HTTP2_MAX_STREAMS` | 100 | they wait |

- **A call counts its longest message until it is over**, by the bytes that have arrived and not by the length that a head
  says. `tonic` keeps the buffer of a stream as large as its longest message was: 300 quiet streams that had sent
  one of 250 kB each still held 75 MB. So with the defaults about 256 calls can be open that have sent the longest
  message. For more streams, set `max_message` lower or `MAX_BODIES_BYTES` higher. What a handler keeps of a stream, or gives to a
  task of its own, does not count. One address gets half of the room at most, so quiet streams from two can fill it, until
  `longest_call` ends them: with a long `longest_call`, that lasts as long.
- **All four kinds of calls**: one message or a stream, in either direction, and both at once. What a handler does not read, the
  client cannot send. What the client does not read, the handler cannot send.
- **A client that takes its call back, or is gone, ends the handler** where it waits. This is not so for other routes. Work
  that must not stop halfway belongs in a transaction, or in a task of its own.
- **A client that does not read** holds its call open for longer than `longest_call`: until `WRITE_TIMEOUT_SECONDS` is over, 30 s. The
  handler is gone by then.
- **It needs TLS**, since `ironwire-web` speaks HTTP/2 only over TLS. Over HTTP/1.1 a call is a 505. HTTP/3 works too.
- `signed_in` (feature `security`) wants a token or a session, and puts the `AuthUser` in the extensions of the request. The
  middleware of routes works too: `into_router().route_layer(auth.require_role("ADMIN"))`. With the session of a browser, a page
  of another site is refused, as for any route.
- **A stream ends with the sign-in**, `UNAUTHENTICATED`, when the token is over (and `JWT_LEEWAY_SECONDS` too) or the session
  reaches `SESSION_SECONDS`. A single answer that the handler was at work on is still sent. A token that is revoked and a sign-out
  are not seen before that; `longest_call` is the limit for them.
- An `AppError` becomes a status with `map_err(to_status)`. The cause of a 5xx stays in the log.
- `health` is `grpc.health.v1`, for Kubernetes and load balancers. It says `NOT_SERVING` while the server stops. It answers without
  a sign-in, so all who ask share one result for a second, and a check goes on to its end when whoever asked is gone.

A `Channel` (feature `client`) is for the clients that `tonic` makes:

```rust
let channel = Channel::new(ChannelConfig::new("https://stock.internal:8443"))?;
let level = StockClient::new(channel.on_behalf_of(&caller)).count(item).await.map_err(opaque)?;
```

- **`map_err(opaque)`, and not `?` alone**: that would give the client the message and the metadata of the other service.
  `opaque` keeps `UNAVAILABLE` and `DEADLINE_EXCEEDED`, makes `INTERNAL` of all else, and writes the rest into the log. For what
  the client may know, look at the code first: [the example](examples/grpc/src/main.rs) does so for `NOT_FOUND`.

- **A deadline goes on.** A handler that calls another service waits no longer than its own client does, and tells the other
  service so. That does not reach a task that the handler has spawned.
- The trace goes on by itself. The request ID goes along with `on_behalf_of`, and the token of the user only with
  `forward_auth`, which is off.
- **Nothing is sent again, and there is no circuit breaker**: a call that has failed may have done its work.

It does not do: gRPC-Web, reflection, and several servers behind one name (a proxy or a service mesh does that). Compression
is off; whoever turns it on for a service has to set `max_decoding_message_size` too, since `max_message` is
the length on the wire and what counts for `MAX_BODIES_BYTES` too: `tonic` allows 4 MiB otherwise. For a `401`, `429` or `503` of a middleware there is no gRPC status in the answer: clients make one of the
code, as gRPC says.

How calls end is measured: `rpc.server.call.duration` and `rpc.client.call.duration`, by method and status. Methods that do
not exist are `_OTHER`, and so is one that does until the first call of it gets past the sign-in.

## HTML pages and forms

`ironwire-html` answers with pages from [`askama`](https://crates.io/crates/askama) (0.16.1,
September 2026), which checks the templates when the program is compiled.

```rust
#[derive(Template)]
#[template(askama = ironwire_html::askama, path = "people.html")]   // in templates/
struct People { names: Vec<String> }

async fn people(State(db): State<Database>) -> Result<Page<People>, AppError> {
    Ok(Page(People { names: names(&db).await? }))
}

async fn add(new: Result<Valid<Form<New>>, AppError>) -> Result<SeeOther, Page<NewPage>> {
    // On an error, show the form again with `error.fields()`.
    // After success, `SeeOther::to("/people")`: then nobody sends it twice by accident.
}
```

- What a template prints is escaped, between tags and in attributes with quotes. Not with the
  filter `safe`, and not in a template whose name does not end in `.html`.
- Each page has a `Content-Security-Policy`: a browser runs only scripts that are files of
  this site, and none that is written into the page. So a link to `javascript:` that a user
  has written does nothing, and neither does something that you forgot to escape. Styles
  have to be files too. A page can set another policy.
- `Form<T>`, in `ironwire-web`, reads a form that was sent with `method="post"`: a field that
  was left empty is `None`, a box that was ticked `true`. `Valid<Form<T>>` checks it.
- The sessions of `ironwire-security` refuse a form that a page of another site sends.
- `SeeOther::to` only leads to pages of this site.

It does not do: forms with files, several values with one name (as from a list in which many
can be chosen), templates that change while the program runs, and texts in several languages.

## A database

`ironwire-data` puts one pool of PostgreSQL connections in the state of an
application, for SeaORM 2 (`db.orm()`) and for plain SQLx (`&db`):

```rust
const ITEMS: Repository<item::Model, i64> = Repository::new();

async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<item::Model>, AppError> {
    ITEMS.find_by_id(db.orm(), id).await?.map(Json).ok_or_else(AppError::not_found)
}

async fn move_stock(State(db): State<Database>, ...) -> Result<StatusCode, AppError> {
    let transaction = db.begin().await?;
    MOVEMENTS.save(&transaction, movement).await?;   // a `?` from here on undoes it all
    ITEMS.save(&transaction, item).await?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::CREATED)
}
```

- `Repository<T, ID>` has `find_by_id`, `save` (an insert without a key, else an
  update) and `delete`. For other queries, use the SeaORM entity.
- **Plain SQL**: `sqlx::query_as("SELECT ... WHERE id = $1").bind(id).fetch_one(&db)`.
  `&db` is the fastest way to run one statement. SQLx sends a `Sync` and waits for
  the answer each time that it gets a connection back; `&db` hands a connection
  whose statement has ended well straight to the next one. Under load that is 22%
  to 34% more requests on one core ([numbers](../docs/benchmarks.md)).
  - **What does not gain**: `db.orm()`, `Repository`, `db.begin()` and `db.pool()`.
    They go through the pool of SQLx, as before, and share its limit. While they use
    it and it has no connection left, `&db` gives each of its own back at once too.
  - A connection whose statement was cancelled, failed, or was not read to its end
    goes back to SQLx, which cleans and tests it. After a statement other than
    `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `VALUES` or `WITH`, or one of
    `raw_sql`, it is closed, so that no `SET` or `BEGIN` reaches another request.
    That makes such a statement slow: it is for the start, not for each request.
  - **What it cannot see** is a function that changes the session, such as
    `SELECT set_config('a', 'b', false)` or `pg_advisory_lock`. The next user of the
    connection has that too, as with any pool: use `SET LOCAL`, `set_config(..., true)`
    and `pg_advisory_xact_lock` in a transaction. The same goes for a `SET` on
    `db.pool()` or `db.orm()`.
  - `db.pool()` is for what needs a connection of its own, such as `COPY`, `LISTEN`
    or several statements in a row.
- `db.migrate::<Migrator>()` runs the migrations of `sea-orm-migration` that are
  missing, all or none; services that start at once wait for each other.
- **Errors**: a unique or foreign key, or an `EXCLUDE` constraint, that breaks is a 409, an update of no row a
  404, a text with U+0000, for which PostgreSQL has no room, a 422 (SQLite and MongoDB keep it), a database that is
  away or too slow a 503, anything else a 500. Only the log has what the database said.
- **Settings** (`DataConfig`): `DATABASE_URL`, `POOL_SIZE` (10, all opened at
  the start and kept), `POOL_TIMEOUT_SECONDS` (5), `STATEMENT_TIMEOUT_SECONDS`
  (30). TLS to the database needs the feature `tls`, and `?sslmode=verify-full`
  in the URL.
- Values are bound parameters. Do not build SQL out of input with
  `AssertSqlSafe`, `raw_sql` or `execute_unprepared`: nothing checks that.

`examples/crud` has all of it, with its tests: each creates its own database
(`testing::TestDatabase`). To try it:

    scripts/postgres.sh start    # a container on 127.0.0.1, see the script
    cd framework
    (. ./.postgres.env && DATABASE_URL=$TEST_DATABASE_URL cargo run --release -p crud)

What it does not do: other databases but SQLite, read replicas, or a retry of a transaction
that PostgreSQL gave up on (a 503, which the client may retry).

### SQLite

With the feature `sqlite`, `sqlite::SqliteDatabase` keeps the data in one file, for an
application of one instance. `Repository`, entities and migrations are the same.
Without the feature, nothing of SQLite is compiled; with it, SQLite itself is
(3.54.1, through SQLx 0.9.1 of 2026-11-18).

```rust
let db = SqliteDatabase::connect(&SqliteConfig::from_env()?).await?;
db.migrate::<Migrator>().await?;

ITEMS.find_by_id(db.reader(), id).await?;       // waits for no writer
ITEMS.save(db.writer(), item).await?;           // one at a time
let transaction = db.begin().await?;            // the same, for more than one statement
```

- **One writes at a time**: there is one connection to write, and those who want it
  wait in a queue, for `SQLITE_BUSY_TIMEOUT_SECONDS` (5), and then get a 503. So do
  not wait for another service in a transaction. A write through `reader()` is an
  error.
- **What is committed is on the disk**: it waits for that each time, which decides how
  many writes a second there can be. Put many into one transaction.
- **Settings** (`SqliteConfig`): `SQLITE_PATH`, `SQLITE_POOL_SIZE` (4, to read),
  `SQLITE_BUSY_TIMEOUT_SECONDS`, `SQLITE_STATEMENT_TIMEOUT_SECONDS` (30: a statement
  is stopped, and a transaction that is still open then fails at its next long one).
- **Differences from PostgreSQL**: make tables `STRICT`, or a column takes a value of
  any type; types are few (times are text or numbers), and a migration that changes a
  column copies the table. SQL written for one may not run on the other.
- **The file** can only be read by the user of the application, and is not encrypted.
  It must not be on a disk of the network. To back it up while it is in use, run
  `VACUUM INTO`, since a copy of the file alone can lack what is in `-wal`.

What it does not do: several instances on several machines, the fast path that
`&Database` has, sessions of `ironwire-security`, and the outbox of
`ironwire-messaging`. No loss of power was tested, only a process that is killed.

## MongoDB

`ironwire-mongo` is a crate of its own, on the official driver (`mongodb` 3.11.0 of
2026-12-10): an application without it does not compile the driver.

```rust
#[derive(Serialize, Deserialize)]
struct Item {
    #[serde(rename = "_id")]
    id: ObjectId,
    name: String,
    stock: i64,
}

impl Entity for Item {
    const COLLECTION: &'static str = "items";
    type Id = ObjectId;
}

const ITEMS: Repository<Item> = Repository::new();

async fn search(State(db): State<Mongo>, Query(it): Query<Search>) -> Result<Json<Vec<Item>>, AppError> {
    let filter = Filter::new().eq("name", it.name).gt("stock", 0);
    Ok(Json(ITEMS.find(&db, filter, Page::of(20).sort_by("_id")).await?))
}
```

- `Repository<T>` has `find_by_id`, `find`, `count`, `insert` (a 409 if the key is
  there), `save` (writes it, there or not), `replace` (a 404 if it is not there),
  `replace_if` and `delete`, and `index` and `unique_index` for the start.
- **A value in a `Filter` is only a value.** `{"$gt": ""}` or a pattern from a client
  finds what is just that. `db.run(...)` gives you the driver for all else: put what
  a client sent under `$eq` there, never a whole filter.
- **Two that change the same document**: the last one wins, as with `save` in
  PostgreSQL. `replace_if` with a `version` field loses no change; its comment has an
  example.
- **`db.transaction(...)`** keeps all changes of a closure or none. If the database
  gives up on it because of another transaction, the closure runs once more, so it
  must not send a mail. It needs a replica set, which can be of one server.
- **What has begun goes on** if the client hangs up or the time is over, since the
  driver asks not to be interrupted. So after a 503 a change can still have been
  made. There are never more operations than connections; others wait, and then get
  a 503.
- **Settings** (`MongoConfig`): `MONGODB_URL` (with a database, and `?tls=true` for
  TLS), `MONGODB_POOL_SIZE` (10), `MONGODB_POOL_TIMEOUT_SECONDS` (5),
  `MONGODB_OPERATION_TIMEOUT_SECONDS` (30). `mongodb+srv://` needs the feature `srv`.
  A write counts once a majority of the servers has it; `w=0` is refused.
- The log says which kind of error it was, and for a value that is taken or not
  valid, not which one.

`scripts/test-mongo.sh` runs its tests against a real MongoDB (8.3) in a container,
also with the connection cut and with a server that says nothing.

What it does not do, and `ironwire-data` does: foreign keys, migrations (a document
that lacks a new field needs `#[serde(default)]`), sessions of `ironwire-security`,
and the outbox of `ironwire-messaging`, which are in PostgreSQL. There are no change
streams and no GridFS. TLS, `mongodb+srv://` and a set of several servers, where
another one takes over, were not tested.

## Search

`ironwire-search` finds documents by their words, with OpenSearch or Elasticsearch, through
[`opensearch`](https://crates.io/crates/opensearch) (2.4.0, March 2026), the client of the
OpenSearch project. The client of Elastic only has alpha versions for its servers 8 and 9.

```rust
impl Document for Article {
    const INDEX: &'static str = "articles";
    fn id(&self) -> String { self.id.to_string() }
    fn version(&self) -> Option<i64> { Some(self.changes) }
}

const ARTICLES: Index<Article> = Index::new();

ARTICLES.save(&search, &article).await?;
let query = Query::words(&["title^3", "text"], &typed).eq("kind", "book");
let found = ARTICLES.find(&search, query, Page::of(20)).await?;
```

- What a client typed is only words, or a value: `*`, `OR` or a piece of JSON in it mean
  nothing. All words have to be there, and each can have a mistake.
- `create` makes the index with the fields you name, and refuses documents with others.
- With a `version`, an older state that arrives late does not take the place of a newer one:
  write the index from events, in any order.
- A result is whole or an error: if a part of the index does not answer, or in time, that is a
  503. So is a server that is away. `save_all` names the documents that were not written.
- Settings: `SEARCH_URL`, `SEARCH_USER`, `SEARCH_PASSWORD`, `SEARCH_CA_FILE`. `http://` is only
  for this machine, unless `SEARCH_PLAIN_TEXT=true`.

An index is a copy to look things up in: keep the data in a database. It does not do: changes
of an index that is there, several servers in turn (put a balancer before them), a document
and a row in one transaction (write the document from an event of the outbox), marked words,
numbers for each kind (aggregations), similar documents, and results past the first 10,000.
`Search::client` is the client with all of that.

## Work at certain times

`ironwire-jobs` runs jobs next to the server. Every instance of a service starts them,
and PostgreSQL decides who runs one. The schedules of cron are read by `croner` (5.1.0
of 2026-12-17). An application without this crate compiles none of it.

```rust
let report = Job::new("report", Schedule::cron("0 3 * * MON-FRI", "Europe/Paris")?, move |run| {
    let db = own.clone();
    async move {
        let transaction = db.begin().await?;
        write_report(&transaction, run.due()).await?;
        run.finish_in(&transaction).await?;     // so that its changes count once
        transaction.commit().await.map_err(DataError::from)?;
        Ok(())
    }
});
let jobs = Jobs::new(db.clone()).add(report.limit(Duration::from_secs(600))).start();
Server::new(app(db.clone()), config).run().await?;
jobs.stop().await;                              // before `db.close()`
```

Add `Box::new(JobTables)` to the migrations. The table `jobs` says when each ran last,
and how that ended.

- **One at a time**, however many instances there are. The clock is that of the
  database.
- **A time limit** (`limit`, 5 minutes): a run that takes longer is stopped at its next
  `await`. One that waits for nothing, such as a long computation, cannot be stopped;
  it keeps the job until it ends, and the log says so.
- **Times that were missed come once**, for the last of them, or not at all with
  `Missed::Skip`. A new job begins with its next time.
- **An error is not tried again** before the next time. A run whose instance is killed
  is done again by another one, once its limit is over, 3 times at most. So its work
  can happen twice, except for what is in the transaction of `finish_in`.
- **A stop** waits for runs for 20 seconds (`stop_timeout`). One that is stopped then
  is done again by another instance.
- When the clocks change, a job at an hour that is left out runs once, right after the
  gap, and one at an hour that comes twice runs once.

What it does not do: jobs that are made at run time or come from a queue (use
`ironwire-messaging`), several runs of one job at once, and SQLite.

## Batches

`ironwire-batch` does long work in small parts, and goes on where it stopped: an import
of a file, a calculation for every customer. An application without this crate compiles
none of it. It needs the migration `BatchTables`.

```rust
struct Import(Lines);

impl Step for Import {
    type Place = u64;       // where the next part begins: a byte, an ID, a page

    async fn part(&self, place: Option<u64>, part: &mut Part) -> Result<Option<u64>, AppError> {
        let (lines, next) = self.0.read(place.unwrap_or(0), 500).await?;
        for line in lines {
            part.item(&format!("byte {}", line.start), async |db| save(db, line.text()?).await).await?;
        }
        Ok(next)
    }
}

let batch = Batch::new("import-customers").skip_limit(100).step("read", Import(Lines::new(path)));
batch.run(&db, "2026-12-22").await?;            // the key says which one it is
```

- **Each part counts once or not at all.** Its changes and the place where the next one
  begins are in one transaction. After a crash, an error or `run_until`, the next run with
  the same key goes on there, and one that is done is not done again.
- **One instance at a time.** If that is killed, another one can go on after 30 s
  (`lease`). An instance that has lost its turn without knowing it cannot commit.
- **An item that fails is left out** if `Part::item` does it, with the reason in the table
  `batch_skips`, up to `skip_limit` (0). Its changes are undone, the others stay.
- **A part that fails is tried 3 times** (`tries`), and has a limit of 5 minutes
  (`part_limit`). A step that does not get any further is an error, and not a loop.
- The key and the place are stored as the application gives them: a text with U+0000 is an error in PostgreSQL.
- `status` and `skipped` say how far a batch is, and `forget` lets it begin at the start.
- Nothing starts a batch by itself: call `run` in a job of `ironwire-jobs`, or in a program
  of its own.

What a part does outside its transaction, such as a mail, can be done twice. There are no
steps at the same time and none that depend on a condition: call `run` for several batches,
or decide in a step. `Lines` reads text; there is no reader for CSV or XML in it.

## A cache

`ironwire-cache` keeps values in the memory of one instance, with `moka` (0.12.16 of
2026-08-09). An application without this crate compiles none of it.

```rust
let prices: Cache<i64, Price> = Cache::new(10_000, Duration::from_secs(60));   // in the state

let price = prices.get_or_load(id, || find_price(&db, id)).await?;
prices.remove(&id).await;       // after a change, once its transaction is committed
```

- **Many who ask at once cause one load.** If its client hangs up, the next one loads.
  An error is not kept; those who waited for it get it too.
- **Limits** of time, and of the count or, by `with_sizes`, of the size of the values.
- **Who asks after `remove` gets nothing from before it**, also if that was still being
  loaded.
- `stats()` says how often it was asked, and had to load.

**What to look out for**: a value that is for one user needs the user in its key.
Another instance does not hear of `remove`, and keeps its value until its time is over;
if that is too long, take the `SharedCache` below.

## Redis

`ironwire-redis` is a crate of its own, on the driver `redis` (1.8.5 of 2026-12-12): an
application without it does not compile the driver.

```rust
let redis = Redis::connect(&RedisConfig::from_env()?).await?;       // REDIS_URL, REDIS_PREFIX
let prices: SharedCache<Price> = SharedCache::new(&redis, "prices", Duration::from_secs(60));

let price = prices.get_or_load(id, || find_price(&db, id)).await?;
prices.remove(id).await?;       // after a change, once its transaction is committed

let key = redis.key("visits");  // all else that Redis can do, with the driver
let visits: u64 = redis.run(async |mut it| it.incr(&key, 1).await).await?;
```

- **One connection** for all requests, which comes back by itself. No operation takes
  longer than `REDIS_TIMEOUT_MILLISECONDS` (1,000); an error is a 503 if Redis is away
  or busy. A command that blocks, such as `BLPOP`, needs a connection of its own.
- **`SharedCache`** is the cache above for all instances: `remove` in one counts in all,
  also for a value that another one is loading. Many who ask at once cause one load *in
  each instance*.
- **If Redis is away**, a `SharedCache` loads each value from where it comes from, and
  asks Redis again a second later. `remove` is an error then, and the old value can be
  there until its time is over. The same if Redis starts again without its data, or
  another server takes its place, just while a value is loaded and removed.
- Values are in Redis as JSON, in plain text.
- The feature `tls` is for `rediss://`.
- `RedisStore` keeps the sessions of users in Redis: see "Sign-in".

What it does not do: a Redis cluster, Sentinel, publish and subscribe, streams, and
locks between instances (for jobs, `ironwire-jobs` has them in PostgreSQL). TLS was not
tested against a server.

## Sign-in

`ironwire-security` says who sends a request, and what they may do. **It has
had no outside security review.** The cryptography is that of maintained crates
(`jsonwebtoken` on `aws-lc-rs`, `openidconnect`), and none is written here.

```rust
let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
let admin = Router::new().route("/items", delete(clear)).route_layer(auth.require_role("ADMIN"));
let app = Router::new()
    .route("/me", get(async |user: AuthUser| user.subject().to_string()))
    .nest("/admin", admin)
    .layer(Cors::from_env()?.layer())
    .with_state(auth);      // or a state of which `Auth` is a part, by `FromRef`
```

- **`AuthUser`** as an argument is a 401 if nobody is signed in.
  `auth.require_user()` and `auth.require_role("ADMIN")` are middleware for
  routes: 401, and 403 without the role. `user.require_role(...)?` is for a rule
  inside of a handler.
- **In tests**, `testing::TestIssuer` (feature `testing`) gives out real, signed tokens for the
  users that a test names, with no identity provider.
- **`auth.require_scope("items:write")`** and `user.require_scope(...)?` look at the
  scopes of the access token (`scope`, or `scp`): what its holder may do, which can
  be less than what the user may. The 403 names the scope that is missing. The
  session of a browser has no scopes, so such a route is not for browsers.
- **Access tokens** (`JWT_ISSUER`, `JWT_AUDIENCE`, `JWT_JWKS_URL`): signed JWTs
  with this exact issuer, one of these audiences, a subject and an end.
  `JWT_ALGORITHMS` (RS256) is the list of what is allowed; a token has no say in
  it, and neither `none` nor HMAC can be on it. `JWT_ROLES_CLAIM` says where the
  roles are (`roles`; for Keycloak, `realm_access.roles`), `JWT_LEEWAY_SECONDS`
  (30) how far apart clocks may be.
- **Keys** are read from the JWKS URL, over HTTPS (HTTP only to localhost), kept
  10 minutes, and read again when a token names an unknown one, at most every 30
  seconds. If the issuer is away, they are used for up to an hour; then the
  answer is 503.
- **Tokens that only the issuer can check**, or that it can take back:
  `Auth::with_introspection(Introspector::new(IntrospectionConfig::from_env()?)?)`
  instead of `with_jwt` asks it about each token (RFC 7662). Its settings:
  `INTROSPECTION_URL`, `INTROSPECTION_CLIENT_ID`, `INTROSPECTION_CLIENT_SECRET`,
  `INTROSPECTION_ISSUER`, `INTROSPECTION_AUDIENCE`, `INTROSPECTION_ROLES_CLAIM`.
  - An answer has to name one of the audiences and a subject. Some servers name an
    audience only if they are told to; without one, every token is refused.
  - Keycloak only tells a client about tokens that are for it, so
    `INTROSPECTION_CLIENT_ID` has to be the client in the audience.
  - An answer is kept for `INTROSPECTION_CACHE_SECONDS` (10), but never after the end
    of the token: **one that is taken back can be good for that long**. 0 asks for
    each request. Memory has a hash of each token, not the token, for at most 11,000
    of them.
  - Requests with the same token wait for one answer. At most 64 questions are with
    the server at once, and `INTROSPECTIONS_PER_ADDRESS` (16) for one address, with
    the same rules behind a proxy as `SIGN_INS_PER_ADDRESS` below.
  - If the server gives no answer, or does not let the application ask, that is a
    503, never a yes.
- **A token that is bound to a key** of its sender (`cnf`: DPoP, mTLS) is refused.
  Nothing here checks that key, so it could be a stolen one.
- **Browsers** sign in with OpenID Connect: authorization code, PKCE, `state` and
  `nonce`, each used once. `Oidc::discover(OidcConfig::from_env()?,
  MemoryStore::default())` has `routes()` (`/login`, the path of
  `OIDC_REDIRECT_URL`, `POST /logout` and `POST /backchannel-logout`) and the
  `sessions()` for `Auth::with_sessions`. Its settings: `OIDC_ISSUER`, `OIDC_CLIENT_ID`,
  `OIDC_CLIENT_SECRET`, `OIDC_REDIRECT_URL`, `OIDC_SCOPES`, `OIDC_ALGORITHMS`,
  `OIDC_ROLES_CLAIM`, `SESSION_SECONDS` (8 hours), `SESSION_IDLE_SECONDS` (1 hour; 0
  is no limit), `SESSION_KEYS`.
- **Signing out.** `POST /logout` ends the session here. With `OIDC_LOGOUT_URL`, a
  page of the application that the provider knows, it also sends the browser to the
  provider, which signs the user out there and sends the browser to that page. The answer is
  a small page that goes on by itself, so use a form for it, and not `fetch`. A form of a
  page of `ironwire-html` can do it, whose policy lets forms go to this site only. Without this setting, the user
  stays signed in at the provider, and the next `/login` may let them in without a
  question.
  - The ID token goes with it, in the URL, as the standard has it, so the log of the
    provider can have it. For this, the session keeps it, encrypted with
    `SESSION_KEYS`. If it is longer than 6,000 characters or the key is gone, the
    provider may ask the user whether they mean it.
- **The provider can end sessions too** (OpenID Connect Back-Channel Logout), when a
  user signs out elsewhere or an administrator does it. Tell it the address
  `/backchannel-logout`, which it has to reach itself, not through the browser. It
  sends a signed token, which has to be for this client, not over, and nothing else
  than such a token. It names a session (`sid`), or the user, all of whose sessions
  then end. If it names both, that session ends, and those of the user whose ID token
  did not say to which session of the provider they belong.
  - A sign-in that is on its way ends too if the token names its session. If it only
    names the user, or the ID token names no session, one that finishes a moment
    later stays.
  - If the store is away, the answer is 503. It is up to the provider to try again.
- **To call other services for a user**, set `OIDC_KEEP_TOKENS=true`. The session then
  keeps the access token and the refresh token, encrypted with `SESSION_KEYS`, and the
  browser never gets them.

  ```rust
  // In a handler, with the `Oidc` in the state.
  let token = oidc.access_token(&method, &headers).await?;    // for `Authorization`
  ```

  - It is renewed shortly before its end (a third of its time, 30 seconds at most),
    by one request at a time in all instances, since many providers take each refresh
    token only once. If the client hangs up meanwhile, the new ones are kept. While
    the old one is still good, the other requests get that and do not wait.
  - If the provider refuses to renew it, the session ends: 401. If the provider is
    away, that is a 503 once the token has ended, and the session goes on. All
    requests of a session in an instance get the same failure for a second.
  - If an ID token comes with it, the claims and the roles of the user are renewed
    too. Nothing is renewed unless a handler asks for a token.
  - Many providers give a refresh token only for the scope `offline_access`. Without
    one, there is a 401 when the token has ended, and the user signs in again.
  - **New tokens can be lost, and then that user has to sign in again**, at a provider
    that takes each refresh token once: if an instance is killed right after the
    provider has given them out, if the answer of the provider does not arrive or takes
    longer than 10 seconds, or if the store cannot keep them. It tries that five times
    in 4 seconds, and for 10 seconds at most.
  - It has to be in every `SESSION_KEYS` for as long as sessions last: after the key is
    gone, `access_token` is a 401 until the user signs in again.
- **Several providers:** `Oidc::discover_all(OidcConfig::several_from_env()?, store)`.
  `OIDC_PROVIDERS=google,staff` has their names, `OIDC_GOOGLE_ISSUER` and so on what
  each needs, and the paths are `/login/google` and `/backchannel-logout/google`.
  - Each needs a redirect URL of its own, and a sign-in that began at one cannot end
    at another. A provider that says it names itself in its answers (RFC 9207) has to.
  - All have to answer when the application starts.
  - **The same person is another user at each**, since a user is the issuer and the
    subject together. Do not join them by the e-mail address, which one provider may
    not have checked.
- **A sign-in that is not finished** is kept by the browser only, in a cookie that
  is encrypted (AES-256-GCM-SIV) and good for 10 minutes, so that starting many
  takes no room. The store gets its `state` when the browser comes back with a code,
  and keeps it if the provider takes the code: each works once. If the store has no
  room for more, sign-ins are a 503 until some of them are 10 minutes old, and
  sessions go on.
- **If the provider is away** (no answer, a 5xx or a 429), the answer is 503, and
  the browser can load the page again, 5 times for one sign-in. If it refuses the
  code, that sign-in is over.
- **At most 32 codes** are with the provider at once, and `SIGN_INS_PER_ADDRESS` (4)
  of one IPv4 address or /64 network of IPv6, so that one client does not keep the
  others out. More wait for 5 seconds, and then get a 503. Each instance counts for
  itself.
  - **Behind a proxy**, all clients have its address. `MAX_CONNECTIONS_PER_ADDRESS=0`
    turns this limit off too, unless `SIGN_INS_PER_ADDRESS` is set. Then one client
    can take all 32 places, so **let the proxy limit how often one can ask for
    `/login` and the path of `OIDC_REDIRECT_URL`**. `X-Forwarded-For` is not read:
    anybody can write into it.
  - What is left: somebody with many addresses, about 100 if the provider takes 0.4
    seconds, can still make others wait too long. Those who are signed in already
    notice nothing.
- **`SESSION_KEYS`** has the keys for it, with commas between them; `openssl rand
  -hex 32` makes one. The first encrypts, and all decrypt. Several instances need the
  same. To change a key without a failed sign-in: add the new one at the end
  everywhere, then move it to the front everywhere, then take the old one away
  after 10 minutes. Without `SESSION_KEYS`, each start makes a key of its own.
- `return_to` is a path of the application with at most 500 characters; anything
  else becomes `/`.
- **Sessions** are kept by the application, and the cookie only has a random ID:
  `__Host-`, `HttpOnly`, `Secure`, `SameSite=Lax`. A request that changes
  something is a 403 if a page of another site sent it. A session ends
  `SESSION_SECONDS` after the sign-in, or `SESSION_IDLE_SECONDS` (give or take a
  tenth) after its last use.
- **`Sessions::end_all(issuer, subject)`** ends every session of one user, on all
  devices: when an account is closed, or loses a role.
- **`MemoryStore`** is for one instance, and forgets everybody when it stops.
  **`PostgresStore`**, with the feature `postgres`, is for several instances, and for
  users who stay signed in when the application starts again:

  ```rust
  // `Migrator::migrations` needs all of `session_migrations()`.
  let oidc = Oidc::discover(OidcConfig::from_env()?, PostgresStore::new(db.clone())).await?;
  ```

  - A sign-out counts in all instances at once. All need the same `SESSION_KEYS`.
  - The table `ironwire_sessions` has a hash (SHA-256) of each ID, never the ID. The
    tokens of the provider are in it only with `OIDC_LOGOUT_URL` or
    `OIDC_KEEP_TOKENS`, and encrypted: who reads it cannot sign in with it. **It has the claims of each user
    in plain text**, such as the name and the e-mail address, until the session is
    deleted; `OIDC_SCOPES` decides which there are. Who can write to it can be
    anybody.
  - The clock of the database decides when a session ends, and each request with a
    session is a query. A use is written down at most once in a tenth of
    `SESSION_IDLE_SECONDS`.
  - If the database is away, a request with a session is a 503, not a 401, and the
    session goes on when it is back.
  - Rows that have ended are deleted in batches, when somebody signs in and at most
    once a minute for each instance. Without sign-ins they stay, but let nobody in.
- **`RedisStore`**, with the feature `redis`, does the same in Redis:

  ```rust
  let oidc = Oidc::discover(OidcConfig::from_env()?, RedisStore::new(redis).await?).await?;
  ```

  - What is said above of a sign-out, of what can be read, of the clock and of a 503
    goes for it too. Redis deletes what has ended by itself.
  - Redis must not forget keys to make room, since a sign-in could then be used twice:
    `RedisStore::new` is an error unless `maxmemory-policy` is `noeviction` or there is
    no limit. So use another server than for a cache with a limit.
  - **What Redis loses, it loses**: a server that starts again without its data ends all
    sessions, and one that goes on with older data, such as a copy that takes the place
    of the first, can bring back a session that was ended in the last moments. Where
    that must not be, use `PostgresStore`.
- For another database, implement `SessionStore`.
- **`ClientCredentials`** (`CLIENT_TOKEN_URL`, `CLIENT_ID`, `CLIENT_SECRET`,
  `CLIENT_SCOPES`, `CLIENT_AUDIENCE`) gets tokens for the application itself, and
  keeps each until shortly before its end. If there is none, all who wait get the
  same 503, and the server is asked again a second later.
- **CORS** is closed: no page of another site can read an answer, unless
  `CORS_ORIGINS` names its origin. Such pages send an access token; the session
  cookie is not for them.
- The log says why a token or a sign-in was refused, and never has the token.

`scripts/test-keycloak.sh` runs all of this against a real Keycloak (26.8.4): sign-in,
roles, access tokens that are checked here and there, renewal with refresh tokens
that work once, client credentials, the sign-out there, and a session that its
administrator ends. **Keycloak does not put roles into ID tokens unless told to**: the
client needs a mapper for `realm_access.roles`, as in `scripts/keycloak.sh`.

What it does not do: passwords (that is the provider's work), to take tokens back at
the provider (RFC 7009), encrypted tokens, or proofs that a token belongs to its
sender (DPoP, mTLS). It gives out no tokens either: it is no authorization server,
for which there is Keycloak, for example. A JWT is good until its end, even if the
issuer takes it back, and a session keeps its roles until its own.

`cargo audit` names `rsa` 0.9 (RUSTSEC-2023-0071): how long work with a private RSA
key takes tells something about the key. Here there is no such key, only signatures
to check. The fix is in 0.10, but the newest `openidconnect`, 4.1, needs 0.9.

## Sign-in with LDAP

`ironwire-ldap` asks an LDAP directory, such as OpenLDAP or Active Directory, who has a name
and a password, with the client [`ldap3`](https://crates.io/crates/ldap3) (0.12.1, September
2025). The groups of a person become the roles of `AuthUser`.

```rust
async fn sign_in(
    State(app): State<App>, peer: PeerAddr, method: Method, headers: HeaderMap, Json(form): Json<SignIn>,
) -> Result<Response, AppError> {
    let person = app.directory.sign_in(Some(peer), &form.name, &form.password).await?;
    let person = person.ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED))?;
    let cookie = app.sessions.begin(&method, &headers, person.user()).await?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)], ()).into_response())
}
```

- Set `LDAP_URL` and `LDAP_USER_BASE`; with `LDAP_BIND_DN` and `LDAP_BIND_PASSWORD` the
  application looks for people as itself, and only has to read. `LDAP_GROUP_BASE` is where the
  groups are. For Active Directory, change `LDAP_USER_FILTER` and `LDAP_ID_ATTRIBUTE`.
- The connection is encrypted, with `ldaps://` or with STARTTLS, before any name or password
  is sent. Without, only to this machine.
- What somebody typed is a value in the filter, and never a part of it. An empty password is
  refused here: for many servers, it is the sign-in of a visitor, and good.
- `Ok(None)` does not say whether the name or the password was wrong, and the server gets the
  same questions either way. How long it takes for them is up to the server. If two people have the
  name, nobody gets in with it. A server that is away is a 503, and no wrong password.
- The user is known by an ID of the directory that is never given to somebody else, and not by
  the name.
- **At most 8 sign-ins** (`LDAP_CONNECTIONS`) are with the directory at once, and 2 of one IPv4
  address or /64 network of IPv6 (`LDAP_SIGN_INS_PER_ADDRESS`), so that one client does not
  keep the others out. More wait for half of `LDAP_TIMEOUT_SECONDS` (10), and then get a 503.
  Each instance counts for itself. People who share an address share its places.
  - **Behind a proxy**, all clients have its address. `MAX_CONNECTIONS_PER_ADDRESS=0` turns
    this limit off too, unless `LDAP_SIGN_INS_PER_ADDRESS` is set. Then one client can take all
    8 places, so **let the proxy limit how often one can ask for the sign-in**.
    `X-Forwarded-For` is not read: anybody can write into it.
  - What is left: somebody with many addresses can still make others wait too long. Those who
    are signed in already notice nothing.

`Sessions::new` of `ironwire-security` makes sessions without OpenID Connect, for this or for
any other way in which your application knows its users. It needs `APP_URL`, and refuses a
sign-in that a page of another site sent.

It does not do: a limit on how often somebody tries a password, which the server or a proxy
has to have; groups in groups, but for a filter that the server knows, such as
`(member:1.2.840.113556.1.4.1941:={dn})` in Active Directory; following a server that points to
another one; a new password; Kerberos; changes in the directory. **A person who loses a group
or is locked keeps their session until it ends**: `Sessions::end_all` ends it. It was tested
with OpenLDAP only, and not with Active Directory. It had no outside security review.

## HTTP/2

The feature `http2` of `ironwire-web` adds HTTP/2 to [HTTPS](#https), with the crate
[`h2`](https://crates.io/crates/h2) (0.4.21). Without the feature, nothing of it is compiled.
Clients that can speak it get it, and all others HTTP/1.1, on the same port. Handlers,
middleware, extractors and the settings above stay as they are; `request.version()` says which
it was. Behind a proxy it gives next to nothing, since the proxy already speaks HTTP/2 with
browsers ([study](../docs/study-http2.md)).

**A request of HTTP/2 does not come through the proven parsers of HTTP/1.1.** Its frames, the
compression of its header fields (HPACK), the states of its streams, flow control, and where its
body ends are the work of `h2`, and nothing about them is proven. After that, `ironwire-web`
writes the head that `h2` has decoded as one of HTTP/1.1, and reads that with the same code as
any other. So the same proven functions still decide what is a valid request:

| Step | Proven functions of HTTP/1.1 | For HTTP/2 |
|---|---|---|
| request line, header block | `parse_head` | on the text written from what `h2` decoded, with `push_field` |
| the header fields | `read_fields` | the same |
| framing of the body | `framing` | only to check `Content-Length`; `h2` gives the bytes, which are counted against it |
| chunks and trailers | `chunk_size`, `parse_field` | not used |
| what comes next on the connection | `Lifecycle`, `persistent` | not used |
| route and values of the path | `dispatch_indexed`, `param`, `check_value` | the same |
| head of the answer | `push_status`, `push_field`, `push_content_length` | only to check it; `h2` writes the bytes |

What this does not show: that the client sent what `h2` has decoded
([plan](../docs/study-h2-crate.md#the-plan) to close that gap).

- **Settings**: `HTTP2=false` turns it off without a new build. `HTTP2_MAX_STREAMS` (100) is how
  many requests of one connection are worked on at once.
- **The limits of HTTP/1.1 hold for each request**: size of the head and of the body, time to
  read it, upload rate, `WRITE_TIMEOUT_SECONDS`, 1,000 requests for each connection.
- **`MAX_CONNECTIONS` also bounds requests that are worked on**: each connection has one, and all
  of them together have as many more as the number says, of which those of one address have
  `MAX_CONNECTIONS_PER_ADDRESS`. A request takes its place when all of it is there, and keeps it
  until its handler, or its answer in parts, is done. One that finds no place waits up to 5
  seconds, and then gets a 503.
- **Heads and bodies count for `MAX_BODIES_BYTES`**: each head with its length after HPACK and
  4 KiB more, but for the first 8 KiB of a connection. One address can have half of it.
- **Answers that the client does not take**: those of one address can have 128 MiB, besides one
  answer for each connection, which HTTP/1.1 would hold too. Beyond it, the next handlers of this
  address do not begin: a request waits up to 5 seconds for the client to take something, and
  then gets a 503. If the handler has run already, the answer to a `GET` or `HEAD` becomes a 503,
  and that to any other method a reset (`CANCEL`). With 16 MiB on one connection, its next handlers wait until
  the client takes some, up to `REQUEST_TIMEOUT_SECONDS`. An answer for whose next 64 KiB there
  is no room within `WRITE_TIMEOUT_SECONDS` is given up. **An answer of more than 128 MiB that is not
  the one of its connection can never be sent**, so a handler gives long files in parts
  (`Body::new`): then only the part that waits counts.
- **What one address can take** with the default settings, measured with the clients in the same
  process: 430 MiB for 1,000 connections with 100 requests each whose bodies do not come,
  470 MiB if they also have heads of 12 KB; 160 MiB for 3 connections that ask 100 times for 3 MB
  and take nothing, 430 MiB for 100 such connections. 1,000 of them could take 3 GB, as with
  HTTP/1.1, where each holds one such answer. Meanwhile another address got all of its 30 answers
  without a delay. Several addresses together can still take all that there is for all.
- **Behind a proxy**, with `MAX_CONNECTIONS_PER_ADDRESS=0`, each connection has these shares for
  itself, and `MAX_CONNECTIONS` places. So one connection can fill half of `MAX_BODIES_BYTES` and
  hold 128 MiB of answers; the proxy has to limit its clients.
- **A 503 with `Retry-After` says that no handler has run**, or only one of a `GET` or `HEAD`, so the
  request can be sent again. **After a reset, a cut connection or a 503 without `Retry-After` (the
  time limit of a handler), a `POST` may have been carried out**, as in HTTP/1.1. An order that must
  not happen twice needs a key of its own, which the client sends again with it and the handler
  looks up in the transaction of the order.
- **A request that the client takes back goes on**, as in HTTP/1.1 when a client hangs up, and
  keeps its place among `HTTP2_MAX_STREAMS` until its handler is done.
- **`Methods::streamed` runs a handler as soon as the head is there**, with the body as a stream that it reads while it
  answers, and with a time of its own. Such a handler is dropped if the client takes its request back. The end of an
  answer can have trailers. [gRPC](#grpc) is made of this. Over HTTP/1.1 and HTTP/3, the body still arrives first.
- **A connection ends** (`ENHANCE_YOUR_CALM`) after 100 resets more than requests that were
  finished, or 1,000 frames more than a client needs for what it asks and reads. That is for the
  known attacks: Rapid Reset, MadeYouReset, CONTINUATION, HPACK bombs, and floods of `PING`,
  `SETTINGS`, `PRIORITY`, `WINDOW_UPDATE` and empty frames; a test plays each of them.
- **`:authority` is the `Host`** of the request. If there are both, they have to be the same, and there
  can be one `Host` only.
  It is read a little more strictly than in HTTP/1.1.
- At a stop, clients hear that they should ask no more (`GOAWAY`), and get the answers to what
  they have asked. So they do after 1,000 requests. Then the server waits for them to hang up: a second after they
  last sent something, and `WRITE_TIMEOUT_SECONDS` at most.

It does not do: HTTP/2 without TLS (`h2c`), server push, priorities, and WebSocket over HTTP/2, for which browsers open a connection of
HTTP/1.1 by themselves. It costs the
server about half as much processor time again as HTTP/1.1 over TLS for each request, and 12 KiB
more memory for a connection that waits
([`docs/benchmarks.md`](../docs/benchmarks.md#2026-12-23-http2-in-ironwire-web)). It had no
outside security review.

## HTTP/3

**Experimental.** The feature `http3` of `ironwire-web` adds HTTP/3 to [HTTP/2](#http2) and
[HTTPS](#https), with the crates [`quinn`](https://crates.io/crates/quinn) (0.11.12) for QUIC and
[`h3`](https://crates.io/crates/h3) (0.0.9), which says of itself that it is experimental and can
change at any time. It is off twice: without the feature nothing of it is compiled, and with it the
server speaks HTTP/3 only with `HTTP3=true`. Nothing about it is proven, and it had no outside
security review. Use it to try it, and not where you would miss what it breaks.

It listens over UDP on the port of HTTPS, and tells browsers so (`Alt-Svc`, for one hour, with the
port of `APP_URL`). Clients that cannot reach it go on with HTTP/2 or HTTP/1.1. If somebody else has
that UDP port, the server says so in the log and goes on without HTTP/3.

A request takes the same way as one of HTTP/2 after its head is decoded: it is written as one of
HTTP/1.1 and read with the proven functions of the [table](#http2). **All limits of HTTP/2 hold
here too**, and one address has them once for all versions together: places, heads and bodies,
answers that it does not take, what a reset means, `HTTP2_MAX_STREAMS`, 1,000 requests for each
connection. Besides:

- **An address is proven first.** A client gets a question (`Retry`), which is shorter than its
  packet, and nothing is kept of it until the answer comes from the same address. So the server
  cannot be used to send much to somebody else. That is one round trip more, but for clients that
  were there before.
- **A client can move to another address**, for example from Wi-Fi to a phone network, and its
  requests go on. The handlers see the address that it began with, and its shares stay with that.
- **No 0-RTT**: requests before the end of a handshake could be sent again by somebody who heard them.
- **A flood of first packets keeps new clients of HTTP/3 out**, and not those of HTTP/1.1 and HTTP/2.
  With 220,000 packets each second, all from one machine, most new clients needed 1 second and 2 of 20
  got nothing in 10; with 400,000 and more, most got nothing. Meanwhile HTTPS over TCP needed 1 to 43
  ms. The packets cost nothing but the time to look at them; what is lost are those of others, before
  the server sees them. Limit them before the server, or go without HTTP/3.
- **A connection ends** (`H3_EXCESSIVE_LOAD`) after 100 resets more than requests that were finished,
  100 streams that carry no request, or 256 KiB on those. A stream may have 48 KiB that are no body
  before its head is there, or between two parts of it.
- **A client that is gone without a word** is found out after 30 seconds.
- **What a client does not acknowledge** is kept to be sent again, and a client may never do so. A
  connection has 32 KiB for that. One that needs more gets 1 MiB, until all its answers have arrived,
  while those of its address have less than 64 MiB together. So the worst case is about 96 MiB for the
  1,000 connections of one address. With `MAX_CONNECTIONS_PER_ADDRESS=0`, each connection can have its
  1 MiB. When 64 clients of one
  address load long answers at once, the others go on with 32 KiB for each round trip.
- **A body that is too long** is read on for `WRITE_TIMEOUT_SECONDS` and up to 64 MiB, and nothing of
  it is kept. Chromium (131) does not show the page its 413 otherwise, and waits for ever; for one that
  is longer still, it does so.
- **What one address can take**, measured as for HTTP/2: 670 MiB for 1,000
  connections with 100 requests each whose bodies do not come, 490 MiB for 100 connections that ask
  100 times for 3 MB and take nothing. The client is a larger part of that than there. Another
  address got all of its 30 answers without a delay. The limits do not depend on the version, and
  neither does what they leave open: several addresses together, a proxy in front, and 3 GB for 1,000
  connections that each hold one answer of 3 MB.

What the crates leave open, found while this was made. `h3` reads up to 1 MiB for one head, does not
look for fields such as `Connection`, for `:protocol` in a request that is no `CONNECT`, for a `CONNECT`
with a path, or for the `:status` of an answer in a request, and has no limit for control frames. `quinn` ends an answer that is dropped as if it were whole, and tells of the
new address of a client before that is proven. Its connection IDs have only 24 random bits: with
thousands of connections, a new client now and then got that of another and heard nothing for 15
seconds. `ironwire-web` closes each of these, and a test fails without. One is left: `h3` takes an
empty `DATA` frame in the middle of a body for the end of it, and then ends the connection. No client
is known to send one, and the handler does not run.

It does not do: `CONNECT`, WebSocket, WebTransport, datagrams, priorities, server push, trailers, a
port of its own, and several processes that share a UDP port. `scripts/browser-web.sh` uses it from
Chromium and Firefox; WebKit was not tried. It costs the server about 2.4 times the
processor time of HTTP/1.1 over TLS for a short request, 3.7 times for 100 KB there and back, and
2.6 times for a new connection
([`docs/benchmarks.md`](../docs/benchmarks.md#2026-12-23-http3-in-ironwire-web)), since QUIC does in
the program what the system does for TCP.

## WebSocket

`ironwire-websocket` lets a handler talk with a client for as long as both like, with
`tokio-tungstenite` (0.30.0 of 2026-07-11). An application without this crate compiles
none of it.

```rust
async fn chat(user: AuthUser, upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.until(user.expires()).start(async move |mut socket| {
        while let Some(message) = socket.receive().await? {
            socket.send(message).await?;
        }
        Ok(())
    })
}
```

- **Pages of other sites are refused.** A browser sends the cookies of a user with such a
  request, whatever page asks, and no CORS stops that. So the `Origin` has to be the
  `Host`, or one that you name with `allow_origin`. Behind a proxy, let it pass on `Host`.
  Set `APP_URL=https://...` too, and a page of the same host has to come with HTTPS as well;
  without it, the scheme is not looked at. `X-Forwarded-Proto` is not read.
- **Limits**: a message has 64 KiB at most (`max_message`), whole or in pieces, and a
  longer one is refused before it is read. A client that says nothing for 30 s (`idle`) is
  asked, and has to answer in as long again. One that does not read gets
  `WRITE_TIMEOUT_SECONDS`. Each keeps its place among `MAX_CONNECTIONS`.
- **It ends with a reason**: 1000 when the handler is done, 1011 after an error, which is
  in the log and not in the reason, 1001 when the server stops, or one of yours (`close`).
  The server waits a second for the goodbye of the client before it hangs up.
- Chromium, Firefox and WebKit talk with it over HTTP and HTTPS: `scripts/browser-websocket.sh`.
- `receive` can wait next to something else in `tokio::select!`, and loses nothing.
- Who the client is, is asked once, at the start. **A session or a token that ends does not end the
  conversation by itself**: say `upgrade.until(user.expires())`, and it ends then, with 1008. A sign-out before that is not
  seen: if it matters, look again from time to time.
- A message for all clients of several instances has to go through something they share,
  such as Redis or events.

What it does not do: compression, WebSocket over HTTP/2, STOMP, and calls to other
servers. The proven connection machine ends with the answer to the request; what comes
after is Rust only.

## Server-sent events

`ironwire-sse` tells pages what happens, over HTTP/1.1, 2 and 3. The browser does the work on the other side: `EventSource` comes back
by itself after it has lost the connection, says which event it had last, and gets those since then.
[`sse.rs`](examples/recipes/src/bin/sse.rs) is a whole application.

```rust
let feed = Feed::in_redis("orders", &redis, FeedConfig::default()).await?;     // or Feed::new, for one instance

feed.send(&format!("user:{}", order.user), Event::json("order", &order)?).await?;            // after `commit`

async fn events(user: AuthUser, State(feed): State<Feed>, events: EventStream) -> Result<Response, AppError> {
    events.until(user.expires()).at_most(20).follow(&feed, &format!("user:{}", user.subject()))
}
```

```js
const source = new EventSource('/orders/events');
source.addEventListener('order', it => show(JSON.parse(it.data)));
source.addEventListener('missed', () => location.reload());
```

- **The name of the channel says who gets what.** Never take it from the request without a check of whether the user may have it.
- **A page misses nothing that is still kept**: 5 minutes (`keep`), and 64 MiB for all channels together (`max_bytes`), of which the oldest
  goes first. One that was away for longer gets the event `missed`, then those that are left, and has to load anew what it shows.
  A page that has got no event yet knows where it is too.
- Between the moment when a page is made and the one when it asks for events, some can come. Take `feed.position()` before you read the
  data, write it into the page, and give it to `events.after(...)`.
- **A client that reads slowly holds up nobody**, and nothing piles up for it: it has only a place in what is kept. If it falls behind
  that, it hears `missed`. One that does not read at all is cut after `WRITE_TIMEOUT_SECONDS`.
- **In Redis**, all instances have the same events in the same order, and a page can come back to any of them. Each instance reads
  all events of the feed, for its own memory: for some thousand a second, make several feeds. If Redis is away, `send` is an error, and the
  pages stay; what others have sent comes once it is back. After an error, the event may be sent, or not. If Redis has lost its
  data, all pages hear `missed`. If it comes back with an older copy of it, such as from a snapshot, they do too, as long as an instance or
  the page itself has seen more than the copy has. If only a page has, and others have sent something since, nobody notices.
- Every 15 seconds without an event (`heartbeat`), a line that no page sees keeps proxies from ending the connection, and shows
  whether the client is still there.
- When the server stops, the streams end, and the browsers come back after 1 to 3 seconds (`retry`), not all at once.
- Limits: 10,000 streams for each instance (`max_streams`), then 503, and 64 KiB for an event (`max_event`). **One user can take all
  10,000**, and the browsers of the others do not come back after a 503: say `at_most(20)` for a channel of one user. For a channel that all can
  follow, `MAX_CONNECTIONS_PER_ADDRESS` helps, but over HTTP/2 each connection has up to 100 streams.
- `events.start(async |sender| ...)` is for one client alone, such as an answer that is shown while it is being written. It is dropped
  where it waits when the client is gone. The page has to call `close()` at the last event, or the browser asks again.
- Chromium lost its connection over HTTP/1.1 and HTTP/2 every 300 ms while 1,500 events came, and the server ended the streams over HTTP/2 and
  HTTP/3 as often: it got each once (`scripts/browser-sse.sh`). Firefox and WebKit are in the script, and were not tried yet.

What to know:

- `EventSource` sends cookies, and no header of yours: use a session, or read the stream with `fetch`. It does not come back after an
  answer that is no 200, such as a 401, or the 503 of a proxy: look at `readyState` in `onerror`.
- **Over HTTP/1.1, a browser has six connections for a site, and each stream is one of them.** With HTTP/2 there are about a hundred. For the
  server, each connection counts for `MAX_CONNECTIONS`.
- A sign-out does not end a stream, and neither does a token that is revoked. `until` ends it with the token or the session.
- The ID of an event says when the last event of the feed came, also one of another channel.
- nginx is told not to hold back the answer (`X-Accel-Buffering`). Another proxy can need a setting for that.
- Redis Cluster is not supported, as in all of `ironwire-redis`.
- An event is news, and no record: if one may never be lost, it has to be in the database too, or be
  [an event between services](#events-between-services).

## How much one client can ask

```rust
let limit = RateLimit::new("api", Rate::per_minute(100));                       // for each address
let limit = limit.by_user(&auth);                                              // for each user (feature `security`)
let limit = limit.in_redis(&redis, WhenAway::CountHere);                       // by all instances together (`redis`)
let routes = Router::new().route("/items", get(list)).route_layer(limit);      // 429 with Retry-After to the others

sign_ins.check(&email).await?;                                                 // in a handler, for anything
```

- `Rate::per_minute(60)` lets 60 come at once, and then one each second; `at_once(5)` lets only 5 come at once.
- **A client is an address** unless you say otherwise: one of IPv4, or a /64 network of IPv6. It is the one of the connection.
  Behind a proxy all clients have the same: count by user there, or by a key that you have checked (`by`). `X-Forwarded-For` is
  not read, since anybody can send it.
- In memory it counts 100,000 clients, some 50 bytes for each. If more come, those that have sent the least are forgotten.
- With Redis each request asks it once, in one step. You choose what happens while it is away: `CountHere` counts in each
  instance, so that a client can send as many to each, and `Refuse` answers 503.
- A Redis that is there and says nothing is noticed after `REDIS_TIMEOUT_MILLISECONDS` (1,000). Then it is left alone for a second,
  and asked again. In a trial a third of the requests waited for up to a second. Set it lower if that is too long for you.
- The body of a request has arrived before it is counted.

## Requests that count once

Somebody clicks "Pay" twice, or the answer is lost on its way and the client asks again. With the same `Idempotency-Key`, the
payment is made once, and both get the same answer:

```rust
async fn pay(once: Once, Json(payment): Json<Payment>) -> Result<Response, AppError> {
    let work = match once.begin().await? {
        Turn::First(work) => work,
        Turn::Again(answer) => return Ok(answer),
    };
    store(work.db(), &payment).await?;                    // each change in this transaction
    work.commit((StatusCode::CREATED, "paid")).await      // with the answer, or not at all
}
```

- The key belongs to one user, one method and one path. It is kept with the answer for a day (`keep_for`), as a hash. The answer is
  in the table as it is, with its headers, and has 64 KiB at most.
- 409 with `Retry-After` while the first one is at work, 422 if the key was for another body, query or type of body, 400 without a key.
- An error, or an answer of 400 or more, undoes the work and is not kept: the next try begins anew.
- **Only what goes through `work.db()` counts once.** For another service there is `work.key()`, the same with each try, or an event
  in the same transaction (`ironwire-messaging`). After its time, the same request counts again.
- `Once` comes before the argument that takes the body. After it, each request is a 500, in all versions of HTTP.
- **A repeat gets the answer of the first time, and what comes after `begin` is not done again.** A check that has to hold each
  time, such as for a role that can be taken away, belongs before `begin`, or in an argument such as `AuthUser`.
- Tested with a server that is killed before and after each message that it exchanges with PostgreSQL.

## Calls to other services

`ironwire-client` sends HTTP requests, through `reqwest`:

```rust
let stock = Client::new(ClientConfig::from_env()?.with_base_url("http://stock:8080"))?;

async fn show(State(stock): State<Client>, caller: Caller, Path(id): Path<i64>) -> Result<Json<Item>, AppError> {
    let answer = stock.get("/items").segment(id).caller(&caller).send().await?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Err(AppError::not_found());
    }
    Ok(Json(answer.json()?))       // an error unless it is a 2xx with this JSON
}
```

- **Values go in with `segment` and `query`**, which encode them, and never with
  `format!`: `stock.get("/items").segment(id).query("page", 2)`. A segment that is
  empty, `.` or `..` is an error, and so is a path that would not be sent exactly as
  it is written.
- **Time limits**, always: `HTTP_CLIENT_CONNECT_TIMEOUT_SECONDS` (2),
  `HTTP_CLIENT_TRY_TIMEOUT_SECONDS` (5) for one try, and
  `HTTP_CLIENT_TIMEOUT_SECONDS` (10) for all of them with the pauses.
- **Retries** (`HTTP_CLIENT_RETRIES`, 2), after a random pause that grows, or the
  time in `Retry-After`: if there is no connection or no whole answer, and for
  429, 502, 503 and 504. Only GET, HEAD, OPTIONS, TRACE, PUT and DELETE. A POST or
  a PATCH is sent once, unless the call says `safe_to_repeat()`.
- **A circuit breaker** for each service: after `HTTP_CLIENT_MAX_FAILURES` (5) in a
  row, it is left alone for `HTTP_CLIENT_LEFT_ALONE_SECONDS` (10), and calls
  fail at once. Then one request tries it.
- **`Caller`** passes on the trace context (`traceparent`, `tracestate`) and
  `X-Request-Id`. The caller's `Authorization` only goes to the origins in
  `HTTP_CLIENT_FORWARD_AUTH_TO`, which is empty; cookies go nowhere.
- **A redirect** is followed on the same scheme, host and port only. One to
  elsewhere is the answer that you get.
- **Errors**, with `?`: 504 if the service took too long, 503 if it is away or left
  alone, 502 if its answer is no good. The log names the service, and has neither
  the path nor a header or a body.
- `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` count. A proxy reads what goes over HTTP without TLS, tokens too: with
  `never_proxy: true` in `ClientConfig`, a client goes without.
- An answer is read whole, up to `HTTP_CLIENT_MAX_ANSWER_BYTES` (10 MiB).
- For a program without async code, the feature `blocking` has a
  `BlockingClient`. **It panics in async code**, such as a handler.

What it does not do: HTTP/2, bodies as a stream, or finding and balancing
services, which is the work of Docker Compose or Kubernetes. A whole URL is
yours to check: one that comes from outside can name any machine of your network.

## Events between services

`ironwire-messaging` tells other services what happened, through NATS JetStream:

```rust
// In a handler: the order and its event, or neither.
let transaction = db.begin().await?;
let order = ORDERS.save(&transaction, order).await?;
publish(&transaction, "orders.placed", &OrderPlaced { order: order.id }).await?;
transaction.commit().await.map_err(DataError::from)?;

// In another service: `db` is a transaction, committed if this succeeds.
impl Handler for TakeOut {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let OrderPlaced { order } = event.json()?;
        ...
    }
}
```

`publish` takes the transaction of `db.begin()`, and not that of `db.pool().begin()`. For SQL in it, there is
`Statement::from_sql_and_values` with `execute_raw` (`examples/recipes/src/bin/events.rs`).

`Migrator::migrations` of both needs `Box::new(EventTables)`, and `main` starts
the work next to the server, and stops it after the server:

```rust
let messaging = Messaging::connect(&MessagingConfig::from_env()?).await?;
let relay = messaging.start_relay(db.clone());                                             // sends
let orders = messaging.start_consumer("stock", "orders.placed", db.clone(), TakeOut);      // receives
Server::new(app, config).run().await?;
orders.stop().await;
relay.stop().await;
```

- **Nothing is lost:** `publish` writes into the table `outbox`, and the relay
  deletes an event once NATS has stored it. If NATS is away, events wait there,
  and the service goes on.
- **Nothing is done twice:** NATS delivers an event again until it hears that it
  was handled. The ID of each event goes into the table `inbox` in the handler's
  transaction, so that the second time is noticed. **This holds for what is done
  with `db` only**: a mail or an HTTP call can happen twice.
- **Tries:** if a handler fails, panics or takes longer than
  `EVENT_TIMEOUT_SECONDS` (20), its changes are undone, and the event comes again
  after a pause that grows. After `NATS_MAX_DELIVERIES` (10) it goes to the stream
  `EVENTS_DEAD`, with an error in the log, and stays there until you deal with it.
  A database that is away is no failure of the event.
- **Too long:** `publish` refuses more than 900 KiB. If NATS takes less
  (`max_payload` of the server, `max_msg_size` of the stream), such an event stays in
  `outbox` with a negative `position`, with an error in the log, and the others go
  on. Raise the limit, and then send it again:

  ```sql
  WITH again AS (DELETE FROM outbox WHERE position < 0 RETURNING *)
  INSERT INTO outbox (id, subject, data, traceparent, tracestate)
  SELECT id, subject, data, traceparent, tracestate FROM again ORDER BY position DESC;
  ```

  One that a consumer gives up needs a little more room for its headers. If it has
  none, it stays in its stream, comes back every hour, and is an error in the log.
- **No order:** events can come in another order than they were published in.
- `NATS_URL` has to be set. `NATS_CREDENTIALS_FILE`, `NATS_STREAM` (`EVENTS`, shared
  by services that talk to each other), `NATS_REPLICAS` (1), `NATS_MAX_AGE_DAYS`
  (30: a consumer that is away for longer misses events).

NATS answers before its disk has the event: a process that is killed loses
nothing, but a machine without power can lose the last 2 minutes. If that
matters, use 3 replicas, or `sync_interval: always` in the settings of NATS.

`cargo audit` names `curve25519-dalek` 4.1.3 (RUSTSEC-2026-0620): a wrong result for
a point that somebody else chose, if a nightly compiler built it, which
`rust-toolchain.toml` asks for, and the processor has AVX-512 (`avx512ifma` and
`avx512vl`). Here it only signs with your own key, if `NATS_CREDENTIALS_FILE` has
one. Version 5.1.0 has the fix, and `ironwire-security` uses that one; but
`async-nats` 0.53, the newest, needs `nkeys` 0.4, which needs 4.1.3. It also names
`chrono`, which SeaORM, SQLx and `openidconnect` use, as no longer maintained
(RUSTSEC-2026-0543): that names no fault, and no version without the notice.

### RabbitMQ

With the feature `rabbitmq`, the same outbox, inbox and handlers work with RabbitMQ 4
(`lapin` 4.13.0 of 2026-11-21). Without the feature, none of it is compiled; without the
feature `nats`, which is on by default, nothing of NATS is.

```rust
let messaging = Messaging::connect_rabbitmq(&RabbitConfig::from_env()?)?;      // RABBITMQ_URL
```

- **An event is only kept for consumers that RabbitMQ knows.** NATS keeps all events for
  a while, and a new consumer gets the old ones too. With RabbitMQ, a consumer gets what
  is published after its first start, also while it is away, and an event that no consumer
  has ever asked for is gone. So start a new consumer before what it waits for.
- Each consumer has a queue `events.NAME`, of the kind `quorum`, which is on the disk and
  has replicas in a cluster. An event that fails waits in `events.NAME.wait.MILLISECONDS`
  for its next try, and goes to `events_dead` after `RABBITMQ_MAX_DELIVERIES` (10).
- **A server that is killed in the second after it has made a queue forgets what is in
  it**, though it said that it had it (seen with RabbitMQ 4.3.9 alone on a machine, 3
  times of 3; from one second on, 8 of 8 were there). So this only concerns the first
  start of a consumer, which makes all its queues at once.
- If the subject of a consumer changes, its queue gets events with the old one too, until
  you delete that binding.
- RabbitMQ does not know when it gets an event twice; the inbox does, for `INBOX_DAYS`
  (60).
- `amqps://` is encrypted, and `RABBITMQ_CA_FILE` is for a certificate of your own.
  `amqp://` sends the password as plain text.
- An event that is longer than `max_message_size` of the server stays in the outbox, as
  with NATS.
- Not tested: a cluster of several servers, and a loss of power.

### Kafka

With the feature `kafka` and `Messaging::connect_kafka(&KafkaConfig::from_env()?)?`, the
same `publish`, `Handler`, outbox and inbox work with Kafka, through `rdkafka` (0.40.0 of
2026-11-21), which has the C library `librdkafka` 2.16.0 in it. **This compiles
`librdkafka` and OpenSSL, for which the machine that builds needs a C compiler, `make` and
Perl.** An application without the feature needs none of that.

- `KAFKA_BROKERS` is the only setting that has to be there. **TLS is on** unless
  `KAFKA_TLS=false`; `KAFKA_CA_FILE` is for a certificate of your own. `KAFKA_USER` and
  `KAFKA_PASSWORD` sign in with SCRAM.
- All events are in one topic, `events`, with 6 partitions (`KAFKA_PARTITIONS`), and a
  consumer is a group, `events.NAME`. **Every consumer gets every event and passes over
  those with another subject**, since Kafka cannot choose. No more instances than there are
  partitions get events at the same time.
- An event that fails waits in the topic `events.NAME.wait.MILLISECONDS` for its next try,
  so the others go on, and goes to `events_dead` after `KAFKA_MAX_DELIVERIES` (10).
- Topics that are missing are made, with the number of replicas that the server has as its
  default, which is 1 if nobody has changed it: set `KAFKA_REPLICAS=3` on a cluster, and
  `min.insync.replicas=2` in its servers, so that an event is on two of them before it counts. Topics
  that are there stay as they are, and then the user needs no right to make any.
- Kafka deletes an event after `KAFKA_MAX_AGE_DAYS` (30), whether everybody had it or not.
- An event whose handler kills the process is counted too, in the note that Kafka keeps
  with the place of a group. If it was not the first event of an instance, it can be tried
  once more than `KAFKA_MAX_DELIVERIES`.
- When an instance dies, or Kafka itself was away, Kafka waits 10 seconds for the one that is
  gone before others get its events. Nothing is lost meanwhile.
- Kafka answers before the disk has the event: only replicas help against a loss of power.
- If somebody deletes the topic, it is made again, and events that were in it are gone. If
  somebody makes it again at once, within 10 s, consumers that are running can miss the
  first events in the new one: stop them before.
- **A server of three can be away.** `scripts/test-kafka-cluster.sh` kills, stops and freezes the
  one that leads, twice each, while two services publish and three read: 5,880 of 5,880 events
  were handled once. For up to 31 seconds none was, until the others had taken over.
- Not tested: two servers away at once, a network that is cut between them, OAuth and Kerberos. There are no transactions
  of Kafka: the inbox does what they are for, and in the same database as the work.
- Events with the same key are not in order: an event has no key of yours.

## Work in several services

A transaction ends at the border of a service. `ironwire-saga` is for work that goes over it: take something out of the
stock, then a payment, then the parcel; and if the payment is refused, what was taken goes back.
[`saga.rs`](examples/recipes/src/bin/saga.rs) is a whole application.

```rust
// In the service that begins it.
let buy = Saga::<Order>::new("buy")
    .step("stock", |it| TakeOut { item: it.item.clone() }, |it, cents: i64| it.cents = cents)
    .step("payment", |it| Pay { who: it.who.clone(), cents: it.cents }, |_, ()| ())
    .step_without_undo("mail", |it| it.who.clone(), |_, ()| ())
    .on_end(Tell);
let sagas = buy.run(&messaging, db.clone());
let id = buy.start(&transaction, &order).await?;         // in a handler, in its transaction

// In the service that has the stock.
impl Part for Stock {
    type Ask = TakeOut;
    type Answer = i64;
    async fn act(&self, ask: &TakeOut, call: &Call, db: &DatabaseTransaction) -> Result<i64, AppError> { ... }
    async fn undo(&self, ask: &TakeOut, answer: &i64, call: &Call, db: &DatabaseTransaction) -> Result<(), AppError> { ... }
}
let stock = start_part(&messaging, "stock", db.clone(), Stock);
```

Both services need `EventTables` and `SagaTables` in `Migrator::migrations`, and `start_relay`: what they say to each
other goes through [the outbox and the inbox](#events-between-services), on any of the three brokers.

- **It goes on after a kill**, of any of the processes at any moment. Each `act` and each `undo` counts once, for what is
  done with `db`. A call to somebody else can happen twice: send `call.key()` as its `Idempotency-Key`. It is the same each
  time, and another one in `undo` than in `act`.
- **A 4xx of `act` says no**: what it did in `db` is undone, then the steps before, the last one first. After any other
  error, a panic or no time left, it is tried again, as often as the settings of the broker say.
- **No answer for an hour** (`step_timeout`) undoes the saga, and this step with it, if it was done. A part that comes back later
  does not do it any more.
- **An undo that goes on failing makes the saga stuck**: 5 times 15 minutes (`undo_timeout`), then an error in the log,
  `ironwire.saga.stuck` and an alert. It waits for a person: `stuck` lists such sagas, with the part and the step. Either
  repair the part and call `again`; or do the undo by hand, with `undone_by_hand(&transaction, part, id, step)` **in
  the same transaction, in the database of the part**, and then call `again`. Without that call the part does it a second time as
  soon as it works again, since the questions of before still wait for it. A 409 says that it has undone the step already.
- **Those functions ask for no user**, and neither does `look`: put their routes behind a role, as the example does.
- **`step_without_undo` is for what nothing takes back**, such as a mail. It stays done if a later step says no, so put it
  last.
- **It does not isolate.** Others see each step at once, and may use what will be undone: the last piece is gone for another
  client, though its payment is refused a second later. Say what is not sure in the data (`reserved`, `pending`), let
  `undo` add back a number and not write an old one, and expect that somebody has changed the row since.
- **A saga keeps the steps that it began with.** For other steps, or another form of its data, give the new one another name,
  and let the old one run until `ironwire.saga.open` is 0 for it. One that finds other steps than its own does nothing but
  say so in the log.
- Each question and each answer names its part. One for the step of another part changes nothing, and gives an error in the
  log. It protects against mistakes, not against who can write to the broker.
- A part does one step at a time. Start it several times to do more at once.
- What a saga knows is JSON in the table `sagas`, for 30 days after its end (`keep`); parts forget what they were asked as soon as
  it is over, or at the latest when the saga is deleted. That they had a step stays with them for 90 days more. Do not put secrets
  in it. A text of a client in a refusal is kept too; a NUL in it, which PostgreSQL cannot store, becomes `\u{fffd}`.

## Files from clients

`ironwire-files` reads `multipart/form-data`, the forms with files of browsers, while the client sends it, and writes the
files to a disk or to a store that speaks S3. [`files.rs`](examples/recipes/src/bin/files.rs) is a whole application.

```rust
async fn add(State(files): State<Files>, mut form: Upload) -> Result<Json<Vec<Saved>>, AppError> {
    let mut photos = Vec::new();
    while let Some(part) = form.next().await? {
        if part.is_file() {
            photos.push(files.save(part).await?);
        }
    }
    Ok(Json(photos))
}

let files = Files::new(FilesConfig::from_env()?)?;
let uploads = Uploads::of(&["image/png", "image/jpeg"]).max_file(5 << 20);
Router::new()
    .route("/photos", post(add).streamed(Duration::from_secs(600)))   // for how long the upload can take
    .route("/files", get(download))                                    // only for the links of a disk
    .with_state(...)                                                   // has both, with `FromRef`
```

- **A file is never whole in memory**: at most 0.75 MiB of it for a disk, and 15 MiB for S3, which takes parts of 5 MiB.
  They count for `MAX_BODIES_BYTES`, of which the clients of one address can have half. This needs `streamed`: a handler then begins when the head of the request is there, and
  `MAX_BODY_BYTES` and `READ_TIMEOUT_SECONDS` do not hold for its body. It works over HTTP/1.1, 2 and 3.
- **Limits**, all with a default: 10 MiB for a file, 10 files, 50 MiB and 100 parts for a form, 64 KiB for a field that is
  no file (413), and 1 KiB/s on average after the first 30 seconds of waiting (408).
- **What a file is, its first bytes say**, and not its name or what the client says. `Uploads::of` lists what is taken (415
  for others); `Uploads::of_any_kind` takes all. This does not say that a file is harmless: something can begin like a
  picture and be something else too, and a picture can be made to use a fault of the program that opens it.
- **The client chooses no path.** A file gets a name of 128 random bits. `Saved::name` is what the client called it, without
  folders, line breaks, control characters and marks that turn the text after them, to show it.
- **Keep `Saved` in a table**, since the store has only the bytes. The file is written first. If the row is not, nobody knows the
  file: `sweep` removes such files, for a job each night. It leaves all that this module has not made, such as a
  `.DS_Store`, and goes on after a file that cannot be removed.
- **A link** (`files.link(&photo, Duration::from_secs(300))`) gives the file to whoever has it until it ends, at most 7 days.
  For S3 it leads to the store. For a disk it is signed with `FILES_KEY` and leads to `download`, at `FILES_LINKS`
  (`/files`). It cannot be taken back, except by removing the file, or for all by another key.
- **A browser does not run what it gets**: `nosniff`, `Content-Disposition: attachment`, and a `Content-Security-Policy` that allows
  nothing. An `<img>` shows it all the same. S3 sends only the first two of these that are in the link: the kind and the
  disposition.
- `files.folder("shop-7")` is a place for one customer, which finds only its own files.

| Setting | |
|---|---|
| `FILES_DIR` | a folder, the same for all instances. Files and folders are only for the user of the application to write |
| `FILES_KEY` | signs links, at least 32 characters: `openssl rand -hex 32` |
| `FILES_LINKS` | `/files`, or an address with a host in front of it |
| `FILES_S3_BUCKET`, `FILES_S3_ACCESS_KEY`, `FILES_S3_SECRET_KEY` | instead of a folder |
| `FILES_S3_ENDPOINT`, `FILES_S3_REGION` | for a store that is not Amazon's; `us-east-1` |
| `FILES_S3_TIMEOUT_SECONDS` | for one request to the store: 30 |

**Give the bucket a rule that ends multipart uploads that are not complete after a day**: a killed process leaves its own
there, up to the size of the file, and they cost money. No list of files shows them, and `sweep` does not see them. On a disk,
`sweep` removes them.

What it does not do: parts of a file (`Range`), so a film cannot be wound forward from a disk; uploads that go on after a break;
uploads from the browser right into the bucket; a search for viruses; smaller pictures; encryption on a disk; the roles of
machines at Amazon instead of keys. Static files are something else: leave them to a web server.

## Who changed what

`ironwire-audit` writes who changed what and when, in the transaction of the change: if the change is there, its entry is too.
[`audit.rs`](examples/recipes/src/bin/audit.rs) is a whole application.

```rust
let entry = Entry::by(&user, "note.changed").on("note", id).request(&request_id).changed(&before, &after)?;
audit.record(&transaction, entry).await?;            // {"title":{"from":"tea","to":"coffee"}}
transaction.commit().await?;

let chaining = audit.start(db.clone());              // in main
audit.verify(&db, "", None).await?;                  // in a job each night: is the log what was written?
```

- `changed` keeps only the fields that are not the same, `created` and `deleted` all of them, `with` one more. A text of more
  than 2 KiB is kept as its length and hash. An entry with more than 256 KiB is an error, and undoes the change.
  An item, an actor or another text of more than 512 bytes is a 422, and undoes it too.
- **Secrets are left out** by the name of the field: `password`, `secret`, `token`, `cookie`, `pin` and so on, and what `hide("iban")`
  names, which is `iban_number` and `customerIBAN` too. So is the value beside such a name, as in `{"name": "password", "value": "..."}`.
  The entry says only that they changed. A secret in a field with another name is written, and so is one inside of a text.
- **The application can add to the log, and cannot change it**, if it has a role of its own in the database:
  `AuditTables::new().for_role("shop_app")`, with migrations by another role. Without that it can, and says so at its start.
- **A chain shows what somebody else changed.** Each entry gets a hash (HMAC-SHA-256 with `AUDIT_KEY`) of itself and of the one
  before, within a second or so. `verify` finds one that was changed, moved or taken out, also at the beginning. If somebody
  spoils the chain of one customer, those of the others go on, and an error is in the log of the application.
- `find` reads the log by person, item, action and time, 4 MiB at a time; `Filter::before` gives the next ones. `export`
  streams it as lines of JSON, four at a time for each instance, and `verify_export` checks those without the database.
- Entries that are older go if both sides say so: `AuditTables::new().keep(two_years)`, for the database, which then lets the
  application delete nothing that is younger, and `audit.keep(two_years)`, for the application, which reads what goes, stops at an entry
  that is not what was written, and signs with the key where the chain begins from now on.
- An entry can belong to a customer (`tenant`), who then has a chain of their own.

What it does not say:

- **Who has `AUDIT_KEY` can write a new chain**, so whoever controls the application can. It protects from who has the database.
- Entries that are not chained yet, of the last second or so, can go without a trace.
- **Who can write to the tables can add an entry**, and it is chained as any other. `Record::chained` says when that was, by the clock of
  the application, and `Checked::late` counts those with a time that is ten minutes away from it. There are some
  after a time in which nothing ran, too.
- Whoever may connect to the database can hold the lock with which the instances take turns. Then nothing is chained, and the log
  of the application and the alert `AuditIsNotChained` say so.
- Whoever has the role of the application, and not the key, can spoil the chain of a customer for good: by adding a hash that is wrong,
  or by letting old entries go without the right signature. `verify` says so from then on, and nothing here mends it. No younger entry
  goes by that.
- A chain that ends early is still a chain. `verify` sees that only with a `Head` that was kept somewhere else: the log of the
  application has one each hour.
- Only what goes through `record` is in it. Nobody notices a change without one, or one that was made by hand.
- Keep the key as long as the log: another key cannot verify what is there. It cannot be changed for a new one yet.
- What is in the log stays for as long as `keep` says, also about a person who wants to be forgotten: write an ID, and not a name.

## Several customers in one application

`ironwire-tenants` keeps the data of customers apart that share an application, its database and its other servers.
[`tenants.rs`](examples/recipes/src/bin/tenants.rs) is a whole application.

```rust
let sql = format!("CREATE TABLE orders (id bigint ..., item text NOT NULL, {TENANT_COLUMN}, PRIMARY KEY (tenant, id))");
protect(manager, "orders").await?;                                                    // in the migration

let db = TenantDatabase::new(&db, &["public.countries", "public.seaql_migrations"]).await?;    // at the start
let tenants = Tenants::by_claim(&auth, "org_id");

async fn orders(tenant: Tenant, State(shop): State<Shop>) -> Result<Json<Vec<Order>>, AppError> {
    let db = shop.db.begin(&tenant).await?;                                           // sees the orders of this customer only
    ...
}
```

- **The customer comes from who is signed in**, by a claim of the token or by a function of yours, and never from a header, a host name or
  the path. `Tenant` cannot be read from JSON. Take a claim that the identity provider sets, not one that users can change in their profile.
  Who is signed in and has no customer gets a 403.
  Who changes to another customer, or leaves one, has the old one until their token or session is over.
- **In PostgreSQL, a statement that forgets the customer finds nothing.** The table has row-level security, for its owner too, and
  a transaction says once whose it is, until it ends. Without a customer there are no rows, and none can be added.
- **The application does not start if something is open**: if its role goes past the rules (a superuser, `BYPASSRLS`), if it can reach a table
  without the rule or a view that shows all, and you have not named it as shared, or if a foreign key reaches the rows of another
  customer: without `tenant` between two such tables, from a shared table to one of them, or with `CASCADE` to a shared one. So it needs a role of its own, which is not that of the migrations.
- What the rules do not cover: SQL of somebody else (an injection can name another customer), `TRUNCATE`, functions with `SECURITY DEFINER`, and
  that a `UNIQUE (email)` tells one customer that another has it. Say `UNIQUE (tenant, email)`. A shared row that a customer
  cannot delete, because another one uses it, tells that too. An `IDENTITY` counts for all: whoever gets the
  orders 1 and 7 knows of five others. If that matters, take a random number or a UUID.
- **Everywhere else, the key has to have the customer in it, and nothing checks that it does**:

| Where | How |
|---|---|
| a transaction that a module has begun (`once`, a step of a saga, an event) | `tenant.enter(work.db())` |
| `ironwire-cache` | `Cache<(Tenant, u64), Order>` |
| `ironwire-redis`: values, locks, `SharedCache` | `tenant.key(id)` |
| `ironwire-files` | `files.folder("tenants").folder(&tenant.folder())` |
| `ironwire-search` | `TenantIndex`, with the feature `search` |
| `ironwire-messaging` | `tenant.publish(...)` and `Tenant::receive(...)`, with the feature `messaging`; they believe who can write to the broker |
| `ironwire-limits` | `limit.by(\|it\| Tenant::of(it).map(\|it\| it.key("")))`, and then `route_layer(tenants.require())` around it |
| `ironwire-idempotency` | `Idempotency::new(&db, Tenant::with_user)`, with `tenants.require()` around it too: the same user can have two customers |
| `ironwire-sse` | the channel `tenant.key("orders")` |
| `ironwire-audit` | `entry.tenant(tenant.name())` |
| a job, a command | `Tenant::known(&name)`, with a name from a table of your own |

- A transaction costs one round trip more than without a customer, and an index should begin with `tenant`.
- Work for all customers at once, such as a bill for each, is one transaction for each (`tenants.rs`), or a program of its own with another role.
- All customers share the pool, the memory and the servers. A limit for each keeps one from taking it all.

## Tools for AI assistants

`ironwire-mcp` lets an AI assistant call handlers of the application as tools, over the Model Context Protocol (MCP), as the user
who signed in. [`mcp.rs`](examples/recipes/src/bin/mcp.rs) is a whole application.

```rust
let mcp = Mcp::new("notes", "1.0", auth.clone(), McpConfig::from_env()?)?      // MCP_URL
    .tool(Tool::read("search_notes", "Finds the user's notes with a word in them.", search))
    .tool(Tool::change("add_note", "Adds one note for the user.", add).scope("notes:write"));
let app = Router::new().merge(mcp.routes());
```

- **No tool is there but those that you name.** One made with `Tool::change` is left out until `MCP_ALLOW_CHANGES=true`.
- A tool is an `async fn` as every handler, and can be a route too: `AuthUser`, `State`, one `Json<T>` and a
  `Result<Json<T>, AppError>`. The model gets the schema of `T` (`schemars`), and arguments that do not fit it never reach the
  handler; the model hears what is wrong, but not where in a type that has itself inside, or among more than 1000 values. A name
  that is not in the schema is wrong too.
- **Each request needs an access token**, checked by the `Auth` of the application. It has to be for `MCP_URL` (the audience), so
  `JWT_AUDIENCE` is the same. A client without one learns from the answer where to get it (RFC 9728): `MCP_AUTHORIZATION_SERVERS`, or
  else `JWT_ISSUER`. A cookie of a session does not count, whatever a middleware around it lets pass. `role("ADMIN")` hides a tool from all others, and `scope("...")`
  asks for a scope.
- **A tool does not get the token**: what could pass it on, `HeaderMap` and `Request`, does not compile as an argument.
- `Host` has to be the one of `MCP_URL`, or one of `MCP_HOSTS` if a proxy writes another one. `Origin`, which only browsers send, has
  to be the application's own or in `MCP_ORIGINS`.
- Limits, all in `McpConfig`: 120 requests a minute for a user and 600 for an address, 8 tools at once for a user and 64 for all, 20 s
  for a tool, 64 KiB for a message, 16 levels in the arguments (which does not make such a type safe: lists in it multiply too), 256 KiB for a result. With `MAX_CONNECTIONS_PER_ADDRESS=0` there is no limit for an address. Each
  instance counts for itself.
- An `AppError` with 4xx is for the model to read, with its detail. Of any other, it gets only the ID of the request.
- With the feature `audit`, `mcp.audit(audit, db)` writes `tool.called` before a tool runs, `tool.answered` with how it ended,
  and `tool.refused`: the user, the tool and the ID of the request, but not the arguments. If the first cannot be written,
  the tool does not run. If there is no second, the application was
  stopped, or the client went away. Over HTTP/1.1, a tool whose client went away goes on, and has its second entry.

It speaks version 2026-07-28 of the protocol, which has no sessions, and 2025-11-25 and 2025-06-18 for older clients, which get no
session either. So any instance can answer any request. The tests use `rmcp` 3.17, the official client for Rust, with both kinds; that for Python (`mcp` 2.4.1) was tried by hand, and worked with both.

What it cannot do:

- **It cannot protect from prompt injection.** A model reads what a tool gives it, and a text in there, that somebody else wrote,
  can tell the model to call another tool of the same user. A description or a hint, such as that a tool only reads, is nothing that a
  client has to respect, and that a client asks its user before a change is up to the client. So: few tools, each with no more
  than its task needs; no tool that reads what strangers write beside one that sends something out; scopes for changes.
- A model can call a tool twice. If that matters, let it give a key, and write down which ones there were.
- Nobody checks that a `Tool::read` changes nothing.
- Who knows the name of a hidden tool can find out that there is one: with `audit`, the answer takes a little longer.
- There are only tools: no resources, prompts, progress, questions to the user, arguments in headers (`x-mcp-header`), or notice that
  the list has changed.
- It is no authorization server. That has to give out tokens for `MCP_URL`, and to know the clients.

## E-mail

`ironwire-mail` sends mails over SMTP, with `lettre` (0.11.26 of 2026-12-09). An
application without this crate compiles none of it.

```rust
let mailer = Mailer::new(&MailConfig::from_env()?)?;        // SMTP_HOST, MAIL_FROM

let mail = Mail::to((&*user.name, &*user.address))
    .subject("Your order")
    .text("It is on its way.")
    .html("<p>It is on its way.</p>")
    .attach("bill.pdf", "application/pdf", bill);
mailer.send(&mail).await?;
```

- **Encrypted** from the first byte, or after a greeting with `SMTP_TLS=starttls`. If the
  server cannot, or its certificate is not good, it gets nothing. `none` is possible, but
  not with a password, except to this machine. `SMTP_CA_FILE` is for a certificate of
  your own.
- **What a client sent stays where you put it**: no name, subject or file name makes
  another header or recipient, and an address is one address or a 400. In `html`,
  escaping is up to you.
- **One try.** An error says what is known: `Later`, `Busy` and `Unreachable` are a 503,
  and the same mail can be sent again. After `Unsure`, **it may have arrived**, and to
  send it again can make two of it.
- All recipients get a mail or none. That the server accepted it does not say that
  somebody got it: who cannot be reached is told to `MAIL_FROM` later, by mail.
- What has begun goes on if the client hangs up. `SMTP_CONNECTIONS` (4) are on their way
  at once, each for `SMTP_TIMEOUT_SECONDS` (30) at most, with the wait for its turn.
- **Not inside a transaction**, which can be undone when a mail cannot. If it must not be
  lost either, publish an event in the transaction, and send it in the handler of the
  event ("Events between services"); it can arrive twice then.
- `testing::TestMailbox` is a server for the tests of an application, which delivers
  nothing.

What it does not do: signatures (DKIM: leave them to the mail server), OAuth2 as the
login, templates, pictures inside the text, and reading mails.

## Traces and metrics

`ironwire-telemetry` takes the place of `init_logging`:

```rust
let telemetry = Telemetry::start("orders")?;
let app = Router::new().route("/orders", post(create)).layer(HttpLayer::new()).with_state(state);
Server::new(app, Config::from_env()?).run().await?;
telemetry.stop().await;
```

- Each request, each try of a call with `ironwire-client`, and each event
  published or handled is a span, in one trace across all services (W3C Trace
  Context). What a handler logs has the `trace_id` with it.
- A statement of SQL in a trace is a span, with the statement and a `?` for each value that is written in it. Values that
  are bound were never there. Where PostgreSQL and SQLite would read it differently, or the end of a text is not certain, such as
  after `ARRAY['` or in `E'it\'s'`, the rest is left out. In SQLite, a text in `"double quotes"` looks like a name, and stays. The log is another matter:
  SQLx writes a statement there as it is if it takes longer than a second, or all with `RUST_LOG=debug`. Those lines stay on the
  standard error and do not go to the collector.
- They go to a collector over OTLP (protobuf on HTTP) if
  `OTEL_EXPORTER_OTLP_ENDPOINT` is set, such as `http://collector:4318`. The other
  variables of OpenTelemetry work too: `OTEL_SERVICE_NAME`,
  `OTEL_TRACES_SAMPLER`, `OTEL_EXPORTER_OTLP_HEADERS`.
- A span has the path of a request, and neither its query, a header nor a body.

- With `OTEL_LOGS_EXPORTER=otlp` the log goes there too, each line with its trace. It stays on the standard error.
- With the feature `prometheus`, `telemetry.prometheus()` gives the metrics as text to a
  Prometheus that asks for them: see the next section.

What is measured, without a line of code for it. The names are those of OpenTelemetry where it has one:

| Of | Metrics |
|---|---|
| requests | `http.server.request.duration` by method, route and status; `http.server.active_requests` |
| connections | `ironwire.http.connections` by version of HTTP, and `.limit`; `ironwire.http.upgraded` (WebSocket) |
| memory of requests | `ironwire.http.bodies`, `ironwire.http.unsent` |
| what the server refused | `ironwire.http.refused` by reason |
| gRPC | `rpc.server.call.duration`, `rpc.client.call.duration`, by method and status |
| limits, and requests that count once | `ironwire.limit.refused` by limit and reason; `ironwire.idempotency.requests` by result |
| SQL | `db.client.operation.duration` by operation; `ironwire.db.errors` by kind |
| the pool | `db.client.connection.count` by state, `.max`, `.pending_requests`, `.wait_time`, `.timeouts` |
| calls | `http.client.request.duration` by method, service and status; `ironwire.client.circuits.open`; `ironwire.client.refused` |
| files | `ironwire.files.transferred` by direction, `ironwire.files.refused` by reason |
| the audit log | `ironwire.audit.waiting`: for how long the oldest entry waits to be chained |
| tools for assistants | `ironwire.mcp.calls` by tool and outcome |
| server-sent events | `ironwire.sse.streams` and `ironwire.sse.missed`, by feed |
| sagas | `ironwire.saga.open`, `ironwire.saga.stuck`, `ironwire.saga.ended` by result |
| events | `messaging.client.sent.messages`, `messaging.process.duration`, `ironwire.events.given_up`, `ironwire.events.lag` |
| the outbox | `ironwire.outbox.events`, `.age`, `.aside` |
| jobs | `ironwire.job.duration` by job and result |
| caches | `ironwire.cache.asked`, `.loaded`, `.size`, `.limit` by the name from `named` |
| the process | `process.memory.usage`, `process.cpu.time`, `process.thread.count`, `process.unix.file_descriptor.count`, `process.uptime` |
| Tokio | `ironwire.tokio.tasks`, `.workers`, `.busy`, `.queue` |
| the allocator | `ironwire.allocator.allocated`, `.active`, `.retained`, with `ironwire-heap` |
| growth | `ironwire.growing`, `ironwire.growth.per_hour`, `ironwire.watched` |

No label is a path, an ID or an address of a client, so their number has an end: a client names the first 20 services that it
calls, and calls the others `_OTHER`. An application can add its own metrics with `opentelemetry::global::meter`.

What they do not say: SQLx says when a statement ends and not whether it failed, so its time has no error with it, and
`ironwire.db.errors` counts those that became a `DataError`. How many events wait is asked every 15 seconds, between two
events: while a handler hangs, the number stays. The outbox does not say when an event came, so its age begins when the relay sees it.

What it costs: about 1% of the requests per second of a handler that only says "hello", with and without `HttpLayer`, against
the version before it measured all this (two threads, 32 connections, three runs of each, which differ by up to 2%). `HttpLayer`
itself, which makes a span of each request, takes more than a third of what so small a handler can do, as before. No trace was
sent, and the log had only errors.

### To look at it

```sh
scripts/observability.sh start      # Grafana on http://127.0.0.1:3000; it says where the password is
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 OTEL_LOGS_EXPORTER=otlp ./shop
```

This starts Grafana, Prometheus, Tempo, Loki and the collector of OpenTelemetry in containers
([`observability/`](observability/compose.yaml)), with dashboards (overview, HTTP, SQL, events, memory and leaks) and alerts for errors,
slow answers, a full pool, events that do not go on, growth, few descriptors left and many restarts. From a point in a
curve to its trace, and from there to its log and back, it is one click.

- It is for one machine: on 127.0.0.1 only, with a password that is made at the start, 2.3 GB of memory at most, and 30 days
  or 2 GB of metrics, 7 days of logs and 3 of traces. **Whoever can use this machine can send to it**: the collector asks nobody who
  they are. `stop` keeps what it has, `remove` deletes it.
- On Linux, the addresses of containers can be reached from the whole machine. Prometheus, Tempo and Loki answer only who has the
  certificate that is made at the first start, in `.secrets/` beside the password. Who may use Docker here can read all of it.
- The alerts are shown in Grafana and go to nobody, until you say where in `alerting` of its settings.
- The dashboards are written by [`observability/dashboards.py`](observability/dashboards.py). What you change in Grafana is gone with its container.

### What keeps growing

It also looks for leaks. It keeps the numbers of the last three days in little room, and writes one warning if memory, tasks,
threads, open files, connections or a queue keeps growing at the same load, with how much and the likely owner:
[My application uses more and more memory](../docs/memory.md). `watch("mails to send", || ...)` adds what only the application
knows. `GROWTH_WATCH=false` turns it off; `GROWTH_MEMORY_MB`, `GROWTH_COUNT`, `GROWTH_WARM_UP_MINUTES`, `GROWTH_WINDOW_HOURS` and
`GROWTH_REPEAT_HOURS` change it. It says "may": something that warms up for a day looks like a leak, and is taken back later.

### Which function holds the memory

`ironwire-heap` takes jemalloc as the allocator of the program, which keeps a sample of who asked for memory:

```rust
ironwire_heap::use_it!();                       // in main.rs

ironwire_heap::measure()?;                      // the numbers of the allocator, in the metrics
let manage = Manage::new("shop", "1").heap(ironwire_heap::profile);
```

`GET /heap` of `ironwire-manage` then says which calls hold the most, and what has grown since the last time.

- It is there only with a `MANAGEMENT_TOKEN`, also on 127.0.0.1: it names the functions of the program. No values.
- One at a time, at most 5 seconds and 64 MiB, or it is an error. Nothing is written to a disk. The first one reads the names of
  the functions, which takes memory of its own, and keeps it: some MiB, or some tens with debug information. It is not taken again.
- It sees what Rust code asks for, and not the proven core or C libraries.
- It costs about 2 ns for each piece of memory asked for and given back, 12.4 instead of 10.2 (`cargo run --release -p ironwire-heap
  --example cost`, on 4 threads). A profile takes a moment in which the threads wait when they ask for memory.

## For those who run it

`ironwire-manage` answers on an address of its own, so that what it says does not go
out with the application:

```rust
let asked = db.clone();
let health = Health::new()
    .check("database", move || { let db = asked.clone(); async move { db.ping().await } })
    .optional("mail", ping_mail);               // shown, and the application goes on without it
let manage = Manage::new("shop", env!("CARGO_PKG_VERSION"))
    .health(health.clone())
    .setting("PAGE_SIZE", page_size)
    .metrics(telemetry.prometheus())
    .start(ManageConfig::from_env()?)
    .await?;
let app = router.ready_check(move |_| health.clone().ready()).with_state(state);
Server::new(app, config).run().await?;
manage.stop().await;
```

    curl http://127.0.0.1:8090/health       # {"ok":true,"checks":[{"name":"database","ok":true,...}]}

- `/health` says how each check went; 503 if one that is needed fails. Each has 2
  seconds, and they are asked once a second at most, however many ask.
- `/info` has the name, the version, the uptime, and what `info` adds.
- `/settings` has what `setting` was told, `/metrics` the metrics for Prometheus, and `/heap` a profile of the
  memory (`ironwire-heap`). None is there unless the application asks for it.

Who may see it:

- **It listens on 127.0.0.1:8090** (`MANAGEMENT_ADDRESS`). With an address that others
  can reach, it does not start without a `MANAGEMENT_TOKEN` of 32 characters or more,
  which each request then has to send as `Authorization: Bearer ...`. It has no TLS.
- **Without a token, everybody on this machine can read it**, but not a web page through
  the browser of somebody there: a name in `Host` has to be `localhost`. Behind a proxy,
  the proxy has that address, so whoever it lets through can read it.
- **It never shows the environment**, and of a check that fails neither the error nor the
  address: the log has them. What `setting` is told is shown as it is.

- **Silent connections do not keep a probe out.** It has 100 places. When they are taken, the
  connection that has waited longest for a request, or for the rest of one, is closed for the
  new one, whatever address either comes from. A first request has 2 seconds. What is left:
  somebody who opens 100 more in the moment between the connection of a probe and its request.
  Let only those reach the address who need it.

It cannot change anything: no log level, no shutdown, and a profile of the memory only if
`heap` was called. Kubernetes and
load balancers ask the application itself, at `/health` and `/ready`. An application
without this crate compiles none of it. `examples/crud` uses it.

## All applications on one page

`ironwire-board` is a program of its own. It asks the `ironwire-manage` of each application on its list, and shows which are
healthy, what is missing, since when, which version each instance has, and a link to its dashboard in Grafana. The worst come first.

```json
{
  "grafana": "http://127.0.0.1:3000",
  "applications": [
    { "name": "shop", "addresses": ["http://10.0.0.7:8090", "http://10.0.0.8:8090"], "token_file": "shop.token" },
    { "name": "mails", "addresses": ["http://127.0.0.1:8091"] }
  ]
}
```

    cd framework && cargo build --release -p ironwire-board
    BOARD_LIST=applications.json target/release/ironwire-board        # http://127.0.0.1:8095

- **It asks only the addresses on the list**, `/health` and `/info`, every 10 seconds (`BOARD_EVERY_SECONDS`) and by itself. No
  request for the page makes it ask anything, and a redirect to another address is not followed.
- The `MANAGEMENT_TOKEN` of an application is in a file of its own (`token_file`, from the folder of the list), and goes only to the
  addresses of that application. The list and these files are read at the start.
- An address that means something else than it looks like, such as `010.0.0.7`, which is 8.0.0.7, is an error at the start.
- `name` should be the one in Grafana (`OTEL_SERVICE_NAME`), since the link goes there. If an application calls itself something else,
  the page says so.
- **What an application says is text**: at most 100 characters each, escaped, on a page without any script.
- **Who sees it**: 127.0.0.1 only, and a page of another site cannot read it. If others can reach `HOST`, it does not start without
  `BOARD_PASSWORD`, of 16 characters or more, which a browser asks for (HTTP Basic; the name does not matter). Use HTTPS then: `TLS_CERT_FILE`, or
  a proxy in front.

It changes nothing, keeps nothing, sends no alerts (those are in [Grafana](#to-look-at-it)) and does not find applications by itself.
`HTTP_PROXY` and its like do not count here: a proxy would get the tokens.

## Two services

`examples/shop` has the service `orders`, which asks the service `stock` over
HTTP and then publishes an event for it. To run it, after `scripts/build-core.sh`,
each in its own terminal:

    scripts/postgres.sh start && scripts/nats-server.sh
    framework/target/nats-server --addr 127.0.0.1 --jetstream --store_dir /tmp/shop-nats

    scripts/shop.sh stock
    scripts/shop.sh orders

    curl -X PUT -H 'Content-Type: application/json' -d '{"quantity": 10}' http://127.0.0.1:8082/stock/tea
    curl -H 'Content-Type: application/json' -d '{"sku": "tea", "quantity": 3}' http://127.0.0.1:8081/orders
    curl http://127.0.0.1:8082/stock/tea        # 7, once the event has come

Its tests kill both services and NATS, over and over, while clients order, and
then compare the two databases.

## The sample application

`examples/crud` needs Docker for its PostgreSQL and, once, Bazel and Rattle for
the core. From the repository root:

    scripts/build-core.sh         # the proven core as a shared library
    scripts/postgres.sh start     # a container on 127.0.0.1
    cd framework
    (. ./.postgres.env && DATABASE_URL=$TEST_DATABASE_URL cargo run --release -p crud)
    curl http://127.0.0.1:8080/items      # in another terminal

## Speed

On 12 threads shared with the load generator, with every answer checked:
about 500,000 small requests per second without a database, which is **about
half of what the experimental Rattle server does (920,000), for nearly twice the
processor time** (11.0 against 6.8 us per request). The sample application
answers about 25,000 requests per second, about half of them writes, but only
761 when PostgreSQL waits for this machine's slow disk at each commit. The same
small service in Go, Node, Spring Boot and Python is compared in
[docs/benchmarks.md](../docs/benchmarks.md#the-same-crud-service-in-ironwire-go-node-spring-and-python),
with the method and every caveat.

## Fuzzing

[`framework/fuzz`](fuzz/) gives bytes that nobody would send to what reads bytes from outside, with
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz), whose inputs change until they reach new code.
A target does more than wait for a panic:

| Target | What it is given | What has to be true |
|---|---|---|
| `http1` | a connection, whole and cut in pieces | the same answers both times, which `httparse` can read |
| `http2` | frames after the preface, below TLS | whole frames come back, and the connection ends |
| `http3` | streams over real QUIC, from a client that may leave at any step | other clients still get their answers |
| `websocket` | frames after the handshake, whole and in pieces | the same whole frames come back, and none after the goodbye |
| `params` | queries, forms and paths | what is taken is what `form_urlencoded` reads; no NUL, no `/` in a part of a path |
| `forms` | a form with files, whole and cut in pieces | the same parts both times, whose bytes are in it, and no boundary in one |
| `cookies` | `Cookie` fields, and sealed values | a cookie is one that was sent; nothing opens that was not sealed with this key for this purpose, whichever character is changed |
| `graphql` | queries, on the stack that a thread of Tokio has | an answer within 5 seconds |
| `settings` | files of settings | a secret never comes from one |

A panic anywhere ends a target, also one in the task of a connection. `scripts/fuzz-framework.sh` runs
them; the inputs that reached something new are kept in `fuzz/corpus.tar.xz`, and `check` tries them all
in a few seconds.

On 2026-12-23 each target ran for one hour, all eight at once on a machine with 12 threads, on a core built from
`main` after #134: 59 million inputs, from 0.3 million for `http3` to 13 million for `settings`, and
nothing found. Shorter runs before that had found one fault: whether a request line with a version such as
`HTTP/2.0` got 505 or 400 could depend on how its bytes arrived. It is fixed, and has a test.

What this does not say: that there is no fault, only that none was found in that time. Without targets
are the tokens of other servers (JWT, JWKS), what a database, a broker or a mail server answers, and TLS
and QUIC themselves. The proven core was in the process, but the fuzzer does not see its branches, and
its memory was not watched; the sanitizer for addresses was off.

## Build

    scripts/build-core.sh        # once, and after a change in ffi/ or crates/: needs bazel
    cd framework && cargo test   # needs no bazel, and skips the tests with a database
    scripts/test-guide.sh        # follows docs/getting-started.md from a clean clone
    scripts/test-data.sh         # those with PostgreSQL or NATS, and the load test of examples/crud

The build script of `ironwire-core` takes the library from the directory in
`IRONWIRE_CORE_LIB_DIR`. By default that is `framework/core-lib/`
(`.cargo/config.toml`), where `build-core.sh` puts it.

### One file to copy

A program has the library inside, unchanged, so it is one file, and starts from any folder on x86-64 Linux with
glibc 2.34 or later. It adds about 240 KB. At the first call, which is when the routes are read,
`ironwire-core` puts the library in a file that is only in memory (`memfd_create`), and the system's
loader takes it from there: nothing is written to a disk, and no folder is searched.

That needs `memfd_create` and `/proc`, which a container of Docker has, also with a file system that is read-only,
without capabilities and without a shell. Where the program may not have them (`vm.memfd_noexec=2`, or a seccomp
filter), it stops at its start and says so. For such a system, build it with `IRONWIRE_CORE_LINK=dynamic`: it is then
linked to `libironwire_core.so`, and finds that by its own rpath (its build script gets the folder
as `DEP_IRONWIRE_CORE_LIB_DIR`) or by `LD_LIBRARY_PATH`. Without the variable, `LD_LIBRARY_PATH` changes nothing:
another core takes another build. A static libc (`crt-static`, musl) is not possible either way.

A call costs the same both ways: on the 120 heads of `corpus/heads/`, medians of 143.9 to 144.3 ns inside the
program and 143.0 to 143.3 ns linked, in three runs of `examples/bench` each (2026-12-28).
