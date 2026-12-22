# framework

Rust code that uses Ironwire's proven crates through the shared library of
`ffi/`. **Unproven**, all of it: see `docs/trust.md`.

- `ironwire-core`: safe calls to the parsers, the router, the connection
  machine and the response writers, their tests, and a Tokio server and load
  generator that only serve to test them (`examples/`).
- `ironwire-web`: the web framework.
- `ironwire-test`: a client for the tests of an application, without a network.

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
- **Errors** are `application/problem+json` (RFC 9457). Any error that a
  handler returns with `?` is a 500 whose cause is logged and never sent.
  `Router::on_error` changes the format of all of them.
- **Middleware** is any `tower` layer, such as those of `tower-http`:
  `layer` around the application, `route_layer` around routes.
- `GET /health` and `GET /ready` are there, `ready_check` adds a check. Every
  response has an `X-Request-Id`, which is also in each line of the log.
- **Settings** come from the environment (`Config`): `HOST` (127.0.0.1),
  `PORT` (8080), `MAX_BODY_BYTES` (2 MiB), `MAX_CONNECTIONS` (10,000),
  `IDLE_TIMEOUT_SECONDS` (60), `READ_TIMEOUT_SECONDS`,
  `REQUEST_TIMEOUT_SECONDS` and `WRITE_TIMEOUT_SECONDS` (30),
  `SHUTDOWN_DELAY_SECONDS` (0), `SHUTDOWN_TIMEOUT_SECONDS` (30),
  `ACCESS_LOG` (true). `RUST_LOG` and `LOG_FORMAT=json` set the log.
- SIGTERM stops it: requests in flight are answered first.

A test talks to the same connection code through a pipe in memory:

```rust
let client = ironwire_test::TestClient::new(app);
assert_eq!(client.get("/greet/you").send().await.json::<String>(), "Hello you");
```

What it does not do: HTTP/2, TLS (put a proxy in front, as `deploy/` does),
WebSockets, and request bodies as a stream, since the proven connection
machine only answers complete requests. A connection ends after 1,000
requests, for the same reason. `docs/benchmarks.md` has its speed.

## Build

    scripts/build-core.sh        # once, and after a change in ffi/ or crates/: needs bazel
    cd framework && cargo test   # needs no bazel

The build script of `ironwire-core` links the library from the directory in
`IRONWIRE_CORE_LIB_DIR`. By default that is `framework/core-lib/`
(`.cargo/config.toml`), where `build-core.sh` puts it.

A program outside this workspace has to find the library when it starts, so
it needs its own rpath (its build script gets the directory as
`DEP_IRONWIRE_CORE_LIB_DIR`) or `LD_LIBRARY_PATH`.
