# Notes for AI coding assistants

This is an application on [Ironwire](https://github.com/chtouroudev-ui/Ironwire), a web framework in Rust. It looks
like axum and is not axum. **Do not guess a function**: look it up.

- `../examples/recipes/src/bin/`: one small, whole, tested application for each task (JSON, SQL, sign-in, events,
  mail, jobs, cache and more). Its `../examples/recipes/README.md` says which file is for what. Begin with a copy.
- `../api/ironwire-<name>.txt`: every public item of a crate. `grep` there; what is not there does not exist.
- `../README.md`: each module in detail, with its settings.

## How to work

```sh
docker compose up --wait db       # once: PostgreSQL on 127.0.0.1
set -a; . ./.env; set +a          # in each new shell: DATABASE_URL, TEST_DATABASE_URL
cargo test
cargo clippy --all-targets
```

To use one more module, add it to `Cargo.toml` with the same path as `ironwire-web` has there, and never from
crates.io: two copies of `ironwire-web` do not fit each other.

## The right ways

```rust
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

fn routes() -> Router<Shop> {
    Router::new().route("/notes/:id", get(show).put(rename)).route("/name", get(async |State(it): State<Shop>| it.name))
}
```

- **Errors** for a client: `AppError::bad_request("...")`, `not_found()`, `conflict("...")`,
  `AppError::new(StatusCode::...)`, `.with_detail("...")`. The client never sees a cause, only the log does.
- **Validation**: `Valid<Json<T>>` with `impl Validate for T`, which gives a 422 with all wrong fields.
- **Who may do what**: `.route_layer(auth.require_role("ADMIN"))` on the routes before it, and `user: AuthUser` as an
  argument. What belongs to a user has their `user.issuer()` and `user.subject()`, and a handler checks that too.
- **Tables**: a new migration at the end of the list in `src/lib.rs`. Never change one that has run.
- **Settings**: `ironwire_web::settings::{required, optional}`, once, at the start. Secrets come from the environment.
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
| `format!("... {id}")` for SQL | `.bind(id)` |
| `#[derive(sqlx::FromRow)]`, `sqlx::query!` | `query_as::<_, (i64, String)>`; the macros of `sqlx` need it as a dependency of yours |
| `.layer(...)` before `.route(...)` | routes first: a `route_layer` is around those before it |
| `tracing_subscriber::fmt()` | `ironwire_web::init_logging()`, or `Telemetry::start` |
| a mail or an HTTP call inside a transaction | after `commit`, or in the handler of an event |
| a parameter of the path with a `/` in it (`%2F`) | the query, or the body: the path refuses it |

If the compiler says that a function "is not a handler", its notes say how to ask which argument it is.

## What does not exist

Do not write code for these, and say so if they are asked for: files in a form (`multipart`), server-sent events,
gRPC, a limit of requests for each client, static files, a cookie argument (read `HeaderMap`), macros on
handlers, `#[debug_handler]`, dependency injection, MySQL. The body of a request is read whole, up to
`MAX_BODY_BYTES` (256 KiB).

## Tests

`TestClient::new(app(...))` needs no port: `client.post("/notes").json(&body).send().await`, then `status()`,
`json::<T>()`, `text()` and `header("location")`. `TestDatabase::create()` makes a database for one test; call its
`remove()` at the end. A test with a signed-in user needs no identity provider: see `tokens.rs`. Mail, NATS, Redis and
MongoDB have such helpers too, in the module `testing` of their crate, behind the feature `testing`.

Test what is refused as well: nobody signed in, the wrong user, a body that is not valid, an `id` that is not there.
