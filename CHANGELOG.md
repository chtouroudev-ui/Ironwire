# Changes

What changes for somebody who uses Ironwire, the newest first. What a version promises is in
[docs/stability.md](docs/stability.md), and what to do for a new one in
[docs/upgrading.md](docs/upgrading.md). Releases up to 0.13.0 are described on the
[page of releases](https://github.com/chtouroudev-ui/Ironwire/releases).

## Not released yet

### Added

- The template for an application can put HTTPS in front of it (`docker compose --profile https`), and
  `docs/getting-started.md` goes on to a server.
- `scripts/fuzz-framework.sh` fuzzes what reads bytes from outside, with eight targets.
- The public items of each crate, in `framework/api/`, and the rules for versions (`docs/stability.md`).

### Changed

- The template for an application uses PostgreSQL 17.12 instead of 17.6 (#139).
- Not shown in the documents any more, and no promise: `log_layer`, `upgrade::is_https` and
  `trace::{Tracer, set_tracer, adopt, inject}` of `ironwire-web`, and `testing` of `ironwire-messaging`. They
  are for the other crates here, and still compile.

### Fixed

- The container image of an application from the template builds again. It did not since 0.13.0:
  [what to change](docs/upgrading.md#from-012-to-013) in one that you have.
- `ironwire-web`: whether a request line with a version such as `HTTP/2.0` got 505 or 400 could depend on how
  its bytes arrived.

## 0.14.0, 2026-12-23

### Added

- `ironwire-web`: HTTP/2 over HTTPS, with the feature `http2` (#124), with shares for each client address (#128).
- `ironwire-web`: HTTP/3 as an experiment, with the feature `http3` (#131, #135).
- `scripts/fetch-core.sh` fetches the prebuilt core, so that cargo needs no Bazel (#127).
- `manyconn/`: a proven server for many connections (#126, #129).
- `SECURITY.md`, and a daily look for known weaknesses in the crates that the framework uses (#136).

### Changed

- The proven router skips routes, and groups of them, by their first segment. It gives the same answers, faster (#130, #134).
