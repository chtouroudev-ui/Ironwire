# starter

A web service with a PostgreSQL database, on
[Ironwire](https://github.com/chtouroudev-ui/Ironwire): notes that can be
created, read, changed and deleted.

    docker compose up --wait db       # a PostgreSQL on 127.0.0.1
    set -a; . ./.env; set +a          # where it is
    cargo test
    cargo run                         # on http://127.0.0.1:8080

    docker compose up --build --wait app    # or in a container

- `src/note.rs`: the table, its migration, and what each route does.
- `src/lib.rs`: the routes.
- `src/main.rs`: settings, start and stop.
- `tests/api.rs`: the tests, each with a database of its own.
