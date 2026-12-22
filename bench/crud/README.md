# bench/crud

The same small CRUD service over PostgreSQL ([`SPEC.md`](SPEC.md)), written
once per stack, and one script that checks and measures them. Nothing here
is proven.

| Directory | Stack |
|---|---|
| `node/` | Node.js, Fastify, node-postgres |
| `python/` | Python, FastAPI, uvicorn (uvloop, httptools), asyncpg |
| `go/` | Go, `net/http`, pgx |
| `spring/` | Java 21, Spring Boot (Spring MVC on Tomcat), HikariCP, `JdbcClient` |
| [`framework/examples/bench-crud`](../../framework/examples/bench-crud) | Rust, `ironwire-web` on Tokio over the proven HTTP core, SQLx |

Each uses its framework the ordinary way (validation, JSON, routing and pool
from the framework or its usual driver), with the default settings except
those SPEC.md asks for and `-Xmx512m` for Java.

## Run

Needs Linux with 4 CPU cores, PostgreSQL's server binaries, `wrk`, `oha`
(`cargo install oha --version 1.17.0 --locked`), Node 22, Python 3.13, Go and
a JDK 21 with Maven. From this directory:

    (cd node && npm ci)
    (cd python && python3 -m venv .venv && .venv/bin/pip install -r requirements.txt)
    (cd go && go build -o crud .)
    (cd spring && mvn -B package)
    # with framework/core-lib/ made by scripts/build-core.sh, which needs Bazel
    (cd ../../framework && cargo build --release --locked -p bench-crud)
    mkdir -p ironwire && cp ../../framework/{target/release/bench-crud,core-lib/libironwire_core.so} ironwire/
    python3 run.py check          # about a minute: every answer against SPEC.md
    python3 run.py bench          # about two hours, on an otherwise idle machine

`run.py check go` or `run.py bench go node` takes only some of them. The
script starts its own PostgreSQL in a temporary directory and refuses to
measure an implementation that `check.py` finds wrong. Method, results and
caveats: [`docs/benchmarks.md`](../../docs/benchmarks.md).
