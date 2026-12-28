# Notes for AI coding assistants

This is an application on [Ironwire](https://github.com/chtouroudev-ui/Ironwire), a web framework in Rust. It looks
like axum and is not axum. **Do not guess a function**: look it up.

- `../examples/recipes/src/bin/`: one small, whole, tested application for each task (JSON, SQL, sign-in, events,
  mail, jobs, cache and more). Its `../examples/recipes/README.md` says which file is for what. Begin with a copy.
- `../api/ironwire-<name>.txt`: every public item of a crate. `grep` there; what is not there does not exist. What an
  argument means is in the source, `../ironwire-<name>/src/`, in the comment above the function.
- `../README.md`: each module in detail, with its settings.

## How to work

```sh
docker compose up --wait db       # once: PostgreSQL on 127.0.0.1
set -a; . ./.env; set +a          # in each new shell: DATABASE_URL, TEST_DATABASE_URL
cargo test
cargo clippy --all-targets
```

Without Docker, `TEST_DATABASE_URL` can be any PostgreSQL whose user may create databases.

To use one more module, add it to `Cargo.toml` with the same path as `ironwire-web` has there, and never from
crates.io: two copies of `ironwire-web` do not fit each other.

## The right ways

```rust
use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::{AppError, FromRef, Json, Path, Router, State, StatusCode, get};

// The state is `Clone`. A handler takes all of it, or a part that has `FromRef`.
#[derive(Clone)]
struct Shop {
    db: Database,
    name: &'static str,
}

impl FromRef<Shop> for Database {
    fn from_ref(shop: &Shop) -> Database {
        shop.db.clone()
    }
}

// Errors of the database: `.map_err(DataError::from)?`, which knows a conflict (409) and a database that is
// away (503). With `?` alone, all are a 500.
async fn show(State(db): State<Database>, Path(id): Path<i64>) -> Result<Json<String>, AppError> {
    let row = sqlx::query_scalar::<_, String>("SELECT title FROM notes WHERE id = $1").bind(id);
    row.fetch_optional(&db).await.map_err(DataError::from)?.map(Json).ok_or_else(AppError::not_found)
}

// Several changes: a transaction. Without `commit`, all are undone.
async fn rename(State(shop): State<Shop>, Path(id): Path<i64>, Json(title): Json<String>) -> Result<StatusCode, AppError> {
    let mut change = shop.db.pool().begin().await.map_err(DataError::from)?;
    let update = sqlx::query("UPDATE notes SET title = $1 WHERE id = $2").bind(title).bind(id);
    let update = update.execute(&mut *change).await.map_err(DataError::from)?;
    if update.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    change.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

// With an event, `begin` of the `Database` itself: `publish(&change, ...)` takes only that kind of transaction, and
// so does whatever else goes into it. (Entities of SeaORM take it as well. To read a row: `query_one_raw(statement)`,
// then `row.try_get::<String>("", "title")?`.)
async fn remove(State(db): State<Database>, Path(id): Path<i64>) -> Result<StatusCode, AppError> {
    let change = db.begin().await?;
    let delete = "DELETE FROM notes WHERE id = $1";
    let delete = Statement::from_sql_and_values(DbBackend::Postgres, delete, [id.into()]);
    change.execute_raw(delete).await.map_err(DataError::from)?;
    // publish(&change, "notes.removed", &id).await?;
    change.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

fn routes() -> Router<Shop> {
    let name = get(async |State(it): State<Shop>| it.name);
    Router::new().route("/notes/:id", get(show).put(rename).delete(remove)).route("/name", name)
}
```

- **Errors** for a client: `AppError::bad_request("...")`, `not_found()`, `conflict("...")`,
  `AppError::new(StatusCode::...)`, `.with_detail("...")`. The client never sees a cause, only the log does.
- **Validation**: `Valid<Json<T>>` with `impl Validate for T`, which gives a 422 with all wrong fields.
- **Arguments** are read from left to right, before the handler begins, and the first that fails is the answer. One that
  cannot be read, such as `?done=maybe` for a `bool`, is a 400, and JSON without a field or with a wrong type is a 422.
- **Who may do what**: `.route_layer(auth.require_role("ADMIN"))` on the routes before it, and `user: AuthUser` as an
  argument. For one method of a path only, two routers with the same path and different methods, each with its own
  `route_layer`, and `merge` (`tokens.rs`). `user.require_role(...)?` in a handler comes after the arguments, so a body
  that is not valid is refused before the user. What belongs to a user has their `user.issuer()` and `user.subject()`, and a handler checks that too.
- **Several customers in one application**: `ironwire-tenants` (`tenants.rs`). `tenant: Tenant` as an argument, never a header or a
  part of the path; `protect` for each new table, and `db.begin(&tenant)` or `begin_sqlx`. The customer belongs in the key of all that is not
  PostgreSQL: `Cache<(Tenant, i64), T>`, `tenant.key(id)`, `files.folder("tenants").folder(&tenant.folder())`.
- **Dates and times**: `time::OffsetDateTime` for `timestamptz` and `time::Date` for `date`, with `time` and the
  feature `with-time` of `sea-orm` (`bookings.rs`). Not `chrono`, which nobody maintains any more (RUSTSEC-2026-0543).
- **A rule over several rows**, such as no overlap or no more than ten: a constraint, or a lock on the row above them
  with `FOR UPDATE` in the same transaction (`bookings.rs`). To look first and then write lets two through at once.
- **Tables**: a new migration at the end of the list in `src/lib.rs`. Never change one that has run.
- **Settings**: `ironwire_web::settings::{required, optional}`, once, at the start. Secrets come from the environment.
- **Tools for AI assistants**: `ironwire-mcp` (`mcp.rs`). A tool is a handler with one `Json<T>`, where `T` is `JsonSchema` too. It has the
  rights of its user only as far as it checks them, and a model can call it with anything.
- **What a page shows while it happens**: `ironwire-sse` (`sse.rs`), and `ironwire-websocket` only if the page also talks. Send the event
  after `commit`. The name of the channel decides who gets it: never take it from the request without a check.
- **Events**: `publish` in the transaction, `start_relay`, `start_consumer(name, subject, db, handler)`. A name has
  letters, digits, `_` and `-`; a subject is words with dots, where `*` is any word and a `>` at the end is the rest.
  `compose.yaml` has no NATS yet: add what `events.rs` says at its top.
- **Work after an answer**: an event (`events.rs`), written in the transaction. A `tokio::spawn` is lost at a restart.

## Mistakes that are often made

| Not this | But this |
|---|---|
| `/notes/{id}`, `/files/*path` | `/notes/:id`; there is no pattern for the rest of a path |
| `axum::...`, `Extension`, `middleware::from_fn` | `ironwire_web::...`, `State`, a `tower` layer such as those of `tower-http` |
| `axum::serve(listener, app)` | `Server::new(app, Config::from_env()?).run().await` |
| `Server::new(router, ...)` | `Server::new(router.with_state(state), ...)`; without a state, `with_state(())` |
| `State<Database>` when the state is `Shop` | `impl FromRef<Shop> for Database`, as above |
| `(StatusCode, String)` as an error | `AppError` |
| two arguments that take the body | one: a `Json` that is a struct with all fields |
| the guard of a `std::sync::Mutex` over an `.await` | end its block before, or use `tokio::sync::Mutex` |
| `format!("... {id}")` for SQL, or `AssertSqlSafe`, which the compiler proposes | `.bind(id)` |
| SQL put together for a filter that may be left out | one text: `WHERE ($1::boolean IS NULL OR done = $1)`, with `.bind(filter)` for an `Option<bool>` |
| `get(async move \|\| keys.clone())` with a value from outside | the value in the state, and `State(it)` |
| `#[derive(sqlx::FromRow)]`, `sqlx::query!` | `query_as::<_, (i64, String)>`; the macros of `sqlx` need it as a dependency of yours |
| `.layer(...)` before `.route(...)` | routes first: a `route_layer` is around those before it |
| `tracing_subscriber::fmt()` | `ironwire_web::init_logging()`, or `Telemetry::start` |
| a `HashMap` in the state that only grows, `tokio::spawn` for each request, an unbounded channel | `ironwire-cache`, which has a limit; an event or a job; `mpsc::channel(100)`. `../../docs/memory.md` finds what leaks |
| a mail or an HTTP call inside a transaction | after `commit`, or in the handler of an event |
| a parameter of the path with a `/` in it (`%2F`) | the query, or the body: the path refuses it |

If the compiler says that a function "is not a handler", its notes say how to ask which argument it is.

## What does not exist

Do not write code for these, and say so if they are asked for: static files, a cookie argument (read `HeaderMap`), macros on
handlers, `#[debug_handler]`, dependency injection, MySQL. The body of a request is read whole, up to
`MAX_BODY_BYTES` (256 KiB), unless its route is `streamed`, as for files (`files.rs`).

## Tests

`TestClient::new(app(...))` needs no port: `client.post("/notes").json(&body).send().await`, then `status()`,
`json::<T>()`, `text()` and `header("location")`. `TestDatabase::create()` makes a database for one test; call its
`remove()` at the end. A test with a signed-in user needs no identity provider: see `tokens.rs`. To
test real access tokens, `ironwire_security::testing::TestIssuer` gives them out (`tokens.rs`). Mail, NATS, Redis and
MongoDB have such helpers too, in the module `testing` of their crate, behind the feature `testing`. `TestNats` starts
the program at `NATS_SERVER`; `scripts/nats-server.sh` of Ironwire gets one, and then it is not needed to set that.

- A 500 does not say why. Call `ironwire_web::init_logging()` at the start of a test, and the log does.
- A test with `#[ignore]` does not run, and still looks well: the recipes have it for those that need a server. Do not
  copy it, or run them with `cargo test -- --include-ignored`.

Test what is refused as well: nobody signed in, the wrong user, a body that is not valid, an `id` that is not there.
