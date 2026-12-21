# Deploying Ironwire

Ironwire has no TLS (writing TLS in Rattle is out of scope), so it runs
behind a reverse proxy that terminates HTTPS. This folder runs it behind
[Caddy](https://caddyserver.com):

    browser ──HTTPS──▶ Caddy ──HTTP, internal network──▶ Ironwire

- `Dockerfile`: an image `FROM scratch` with the statically linked
  server (about 300 KB) and `ironwire.conf`, run as `nobody`.
- `compose.yaml`: the server on an internal network only (no port of its
  own), with a read-only file system, no capabilities and
  `no-new-privileges`; Caddy in front, published on `127.0.0.1:8443`.
- `Caddyfile`: TLS, security headers, a 64 KB body limit (the server's
  own limit), and health checks on `GET /ready`, which answers 503 while
  the server stops.

## Run it

    deploy/build.sh                    # builds the server, then the image
    docker compose -f deploy/compose.yaml up -d
    curl -k https://localhost:8443/health

`-k` because the local certificate comes from Caddy's own authority. To
serve a real domain, point its DNS at the machine, and run with
`SITE=example.org PUBLISH=0.0.0.0`: Caddy then gets a certificate from
Let's Encrypt. Opening the server to the internet is your decision; read
[`docs/trust.md`](../docs/trust.md) first: the server is experimental.

## Stopping and updates

`docker compose stop` sends SIGTERM: the server stops accepting,
finishes the requests in flight, and exits (see `server/README.md`).
Caddy's health check takes it out as soon as `/ready` answers 503.
