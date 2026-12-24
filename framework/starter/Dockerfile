# The application in an image of its own, without a shell, run by a user that is
# not root. `docker compose` builds it, since it needs the folders `framework` and
# `ffi` of Ironwire besides: see compose.yaml.
#
# The two images below are tags that get security fixes: build again, with
# `docker compose build --pull`, to have them. To pin one by its digest is safer
# against a bad push, and freezes the fixes too, so do that with a tool that
# updates it, such as Renovate or Dependabot.
FROM rust:1-slim-trixie AS build
ARG IRONWIRE
WORKDIR /app
COPY --from=ironwire . ${IRONWIRE}/
# `ironwire-core` checks that the library was built from it.
COPY --from=interface src/lib.rt ${IRONWIRE}/../ffi/src/lib.rt
COPY . .
RUN cargo build --release --locked \
 && mkdir /out \
 && cp target/release/starter ${IRONWIRE}/core-lib/libironwire_core.so /out/

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/ /app/
ENV HOST=0.0.0.0 PORT=8080 LOG_FORMAT=json
EXPOSE 8080
ENTRYPOINT ["/app/starter"]
