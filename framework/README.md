# framework

Rust code that uses Ironwire's proven crates through the shared library of
`ffi/`. **Unproven**, all of it: see `docs/trust.md`.

- `ironwire-core`: safe calls to the parsers, the router, the connection
  machine and the response writers, their tests, and a Tokio server and load
  generator that only serve to test them (`examples/`).
- `ironwire-web`: the web framework.
- `ironwire-data`: PostgreSQL for its applications.
- `ironwire-test`: a client for the tests of an application, without a network.
- `examples/crud`: a sample application, to start from. `examples/bench-crud`:
  the service of `bench/crud/SPEC.md`, to compare with other stacks.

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

## A database

`ironwire-data` puts one pool of PostgreSQL connections in the state of an
application, for SeaORM 2 (`db.orm()`) and for plain SQLx (`db.pool()`):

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
- `db.migrate::<Migrator>()` runs the migrations of `sea-orm-migration` that are
  missing, all or none; services that start at once wait for each other.
- **Errors**: a unique or foreign key that breaks is a 409, an update of no row a
  404, a database that is away or too slow a 503, anything else a 500. Only the
  log has what the database said.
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

What it does not do: other databases, read replicas, or a retry of a transaction
that PostgreSQL gave up on (a 503, which the client may retry).

## Build

    scripts/build-core.sh        # once, and after a change in ffi/ or crates/: needs bazel
    cd framework && cargo test   # needs no bazel, and skips the tests with a database
    scripts/test-data.sh         # those, and the load test of examples/crud

The build script of `ironwire-core` links the library from the directory in
`IRONWIRE_CORE_LIB_DIR`. By default that is `framework/core-lib/`
(`.cargo/config.toml`), where `build-core.sh` puts it.

A program outside this workspace has to find the library when it starts, so
it needs its own rpath (its build script gets the directory as
`DEP_IRONWIRE_CORE_LIB_DIR`) or `LD_LIBRARY_PATH`.
