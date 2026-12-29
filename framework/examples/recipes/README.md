# Recipes

One small, whole application for each task, to copy from: by a person, or by a language model
([llms.txt](../../../llms.txt)). Each file in `src/bin` has the routes, `main` and the tests, and says in its first
lines which crates and settings it needs. CI runs all tests, on real servers. Unproven, as all of `framework/`.

| I want to ... | File |
|---|---|
| answer with JSON, validate, test | [web.rs](src/bin/web.rs) |
| use PostgreSQL: migrations, SQL, transactions | [data.rs](src/bin/data.rs), and with entities [note.rs](../../starter/src/note.rs) |
| use dates and times, lock a row, forbid what overlaps | [bookings.rs](src/bin/bookings.rs) |
| use MongoDB | [mongo.rs](src/bin/mongo.rs) |
| search in texts | [search.rs](src/bin/search.rs) |
| let only signed-in users in, by access token and role; test with a user | [tokens.rs](src/bin/tokens.rs) |
| sign users in with OpenID Connect | [sign_in.rs](src/bin/sign_in.rs) |
| sign users in with LDAP | [ldap.rs](src/bin/ldap.rs) |
| limit how much one client can ask | [limits.rs](src/bin/limits.rs) |
| do something once, however often it is sent | [once.rs](src/bin/once.rs) |
| write down who changed what | [audit.rs](src/bin/audit.rs) |
| keep the data of several customers apart | [tenants.rs](src/bin/tenants.rs) |
| offer tools to AI assistants (MCP) | [mcp.rs](src/bin/mcp.rs) |
| take files from clients, and give them back | [files.rs](src/bin/files.rs) |
| call another service | [client.rs](src/bin/client.rs) |
| send events between services | [events.rs](src/bin/events.rs) |
| do steps in several services, and undo them | [saga.rs](src/bin/saga.rs) |
| send e-mail | [mail.rs](src/bin/mail.rs) |
| show in a page what happens (server-sent events) | [sse.rs](src/bin/sse.rs) |
| use WebSocket | [websocket.rs](src/bin/websocket.rs) |
| answer with HTML pages and forms | [html.rs](src/bin/html.rs) |
| answer GraphQL | [graphql.rs](src/bin/graphql.rs) |
| offer or call gRPC services | [examples/grpc](../grpc/src/main.rs), with its [build.rs](../grpc/build.rs) |
| describe the API with OpenAPI | [openapi.rs](src/bin/openapi.rs) |
| do work at certain times | [jobs.rs](src/bin/jobs.rs) |
| do long work in parts, such as an import | [batch.rs](src/bin/batch.rs) |
| keep values in memory | [cache.rs](src/bin/cache.rs) |
| share values between instances | [redis.rs](src/bin/redis.rs) |
| read settings from files | [config.rs](src/bin/config.rs) |
| see traces and metrics | [telemetry.rs](src/bin/telemetry.rs) |
| find a leak: which function holds the memory | [memory.rs](src/bin/memory.rs) |
| show health to those who run it | [manage.rs](src/bin/manage.rs), and for all applications on one page [`ironwire-board`](../../README.md#all-applications-on-one-page) |

    cargo run -p recipes --bin web                 # from framework/
    cargo test -p recipes                          # those that need no server
    scripts/test-recipes.sh                        # all, from the top folder; needs Docker

Larger ones: [`examples/expenses`](../expenses), pages for people who sign in, with groups, invitations and changes that open pages show; and
[`examples/shop`](../shop), two services that call each other and share events.
