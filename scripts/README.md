# scripts

- `gen_corpus.py`: writes `corpus/` and the tests generated from it. Run
  from the repository root: `python3 scripts/gen_corpus.py`.
- `gen_heads.py`: writes `corpus/heads/` and the tests generated from it.
- `gen_chunked.py`: writes `corpus/chunked/`, chunked bodies for the benchmark.
- `gen_routes.py`: writes `corpus/routes/`, a route table and requests for the benchmark.
- `fetch-core.sh` and `build-core.sh` also make the prebuilt core that the package of `ironwire-core` on crates.io brings: see `docs/publishing.md`.
- `gen_routes_big.py`: writes a larger table (110 routes) and requests, to time the jumps of `dispatch_indexed`.
- `bench.sh [ROUNDS] [line|head|chunked|route]`: benchmarks the proven
  crates against httparse and matchit; see `docs/benchmarks.md`. Needs
  bazel, cargo and awk.
- `load.sh [CONNECTIONS] [REQUESTS]`: runs the experimental server under
  load and checks its answers; see `docs/benchmarks.md`.
- `mutants.py OUT_DIR [CASES] [IDS]`: plants again, one at a time, the
  bugs that the checker rejected while the crates were proven, in a scratch
  copy built with `proved = False`, and runs the crate tests, the
  conformance cases and the fuzzer against each. It edits files in place,
  so run it in a copy. Results: `docs/benchmarks/2026-12-23-mutants/`.
- `fuzz.sh [CASES] [THREADS] [threads | epoll WORKERS] [SEED]`: sends
  mutated requests to the experimental server, checks that every answer
  is whole and well framed and that the server never hangs or dies, and
  compares the first head with httparse; see `docs/benchmarks.md`.
- `conform.sh`: checks the experimental server against 42 cases from RFC
  9112 and RFC 9110, in both modes; fails when a MUST is not met, unless it
  is a documented deviation.
- `fuzz-framework.sh run SECONDS [TARGET...] | check | tidy`: fuzzes what reads bytes from outside in
  `framework/`, with cargo-fuzz; see [framework/README.md](../framework/README.md#fuzzing).
- `build-core.sh`: builds `ffi/` and copies `libironwire_core.so`, and what
  native Rattle answers on the corpus, to `framework/core-lib/`, so that
  cargo needs no bazel.
- `api.sh`: writes the public items of the crates of `framework/` to
  `framework/api/`, with the small program in `api/`. CI compares them.
- `fetch-core.sh`: fetches the prebuilt core of the latest release into
  `framework/core-lib/`, checked by its SHA-256, so that cargo needs no Bazel.
- `load-core.sh [CONNECTIONS] [REQUESTS] [PASSES]`: runs that library in a
  Tokio server under load and checks every answer.
- `bench-core.sh [ROUNDS]`: what a call through that library costs, against
  native Rattle and httparse.
- `load-web.sh [CONNECTIONS] [REQUESTS] [PASSES]`: runs the demo of
  `ironwire-web` under load, with abusive clients, checks the status and body
  of every answer, and stops it under load.
- `conform-web.sh [FUZZ_CASES] [FUZZ_THREADS] [SEED]`: runs the cases of
  `conform.sh` and the fuzzer of `fuzz.sh` against that demo.
- `bench-web.sh [ROUNDS] [REQUESTS]`: compares that demo with the
  experimental server, which has the same routes: speed, latency, processor
  time and memory.
- `bench-tls.sh [ROUNDS]`: what HTTPS costs in that demo next to HTTP: processor time,
  requests per second, and memory of connections that wait.
- `bench-http2.sh [ROUNDS] [FOLDER]`: what HTTP/2 and HTTP/3 cost in that demo next to
  HTTP/1.1 over HTTPS. Writes to `bench/results/bench-http2/`.
- `h2spec-web.sh [FOLDER]`: runs h2spec, the conformance tests for HTTP/2, against that demo, from a
  container image. Needs docker.
- `browser-web.sh [FOLDER]`: asks that demo over HTTP/2 from Chromium, Firefox and WebKit, and over
  HTTP/3 from the first two, in the image of Playwright. Needs docker.
- `soak.sh start|status|heap|stop|remove`: an application that runs for weeks, with clients that check
  its answers, in containers with small limits: [docs/soak.md](../docs/soak.md).
- `observability.sh start|stop|remove`: Grafana with metrics, traces, logs and alerts of applications, on 127.0.0.1
  only: [framework/README.md](../framework/README.md#to-look-at-it). `check-dashboards.py` compares its dashboards
  with the metrics that the code has, and CI runs it. `test-observability.sh` starts both it and `soak.sh`, and checks that each
  query, the alerts and the links have an answer, and that the stores give none to somebody without the certificate.
- `bench-data.py BEFORE AFTER OUT`: compares two builds of
  `framework/examples/bench-crud` in turn, with the requests and the database
  of `bench/crud/run.py`.
- `postgres.sh start|stop|remove`: a PostgreSQL in a container of its own, on
  127.0.0.1 only, for the tests of `framework/`.
- `new-app.sh DIRECTORY`: makes a new application out of `framework/starter`.
- `test-recipes.sh`: runs the tests of `framework/examples/recipes` and `examples/expenses` on real servers, in containers
  that it makes and deletes, and compiles the code in `llms.txt` and `framework/starter/AGENTS.md`.
- `test-guide.sh`: runs the commands of `docs/getting-started.md` as they are
  written, from a clean clone.
- `keycloak.sh start|remove`: a Keycloak in a container of its own, on 127.0.0.1
  only, and `test-keycloak.sh`, which runs the sign-in of `ironwire-security` against
  it.
- `test-grpc.sh`: calls an application of `ironwire-grpc` with a client that is not ours, `grpcurl`.
- `mongo.sh start|remove`: a MongoDB in a container of its own, on 127.0.0.1 only,
  and `test-mongo.sh`, which runs the tests of `ironwire-mongo` against it.
- `redis.sh start|remove`: a Redis in a container of its own, on 127.0.0.1 only, and
  `test-redis.sh`, which runs the tests that need it.
- `s3.sh start|remove`: a store that speaks S3 (SeaweedFS) in a container of its own, on 127.0.0.1 only, and
  `test-files.sh`, which runs the tests of `ironwire-files` against it.
- `rabbitmq.sh start|remove` and `kafka.sh start|remove`: a RabbitMQ and a Kafka in
  containers of their own, on 127.0.0.1 only, for the tests of `ironwire-messaging`.
- `mail.sh start|remove`: two mail servers in containers of their own, on 127.0.0.1
  only, which deliver nothing, and `test-mail.sh`, which runs the tests of
  `ironwire-mail` against them.
- `ldap.sh start|remove`: an OpenLDAP with a few people in it, in a container of its
  own, on 127.0.0.1 only, for the tests of `ironwire-ldap`.
- `search.sh start [opensearch|elasticsearch]` and `search.sh remove`: one of the two in
  a container of its own, on 127.0.0.1 only, for the tests of `ironwire-search`.
- `test-kafka-cluster.sh [PROGRAM]`: events through three Kafka servers of its own, of which one at a
  time is killed, stopped or frozen. Needs docker, 3 GB of memory, 6 minutes, and `postgres.sh start`.
- `browser-websocket.sh [PROGRAM]`: talks with `ironwire-websocket` from Chromium, Firefox and WebKit,
  over HTTP and HTTPS, in the image of Playwright. Needs docker.
- `browser-sse.sh [PROGRAM]`: pages in Chromium, Firefox and WebKit follow a feed of `ironwire-sse` over HTTP/1.1, HTTP/2 and HTTP/3
  while their connections are cut. Needs docker, or `LOCAL=true` for the Chromium of this machine.
- `test-websocket.sh`: lets the Autobahn test suite, in a container, judge
  `ironwire-websocket`.
- `nats-server.sh`: copies the NATS server for the tests out of its image to
  `framework/target/`.
- `shop.sh stock|orders`: runs one of the two sample services.
- `test-data.sh [CLIENTS] [ROUNDS]`: runs the tests that need them, and loads the
  sample application, checking every answer and the final state.

Planned: `check-all.sh` (build, proofs, tests). Until then:
`bazel build //crates/... && bazel test //crates/...`.

## check_patterns.sh

Lists `match` arms whose pattern is a lone lowercase name, which binds
every value, and fails unless the line says `// catch-all:`. See
`docs/trust.md`, known Rattle limitations.
