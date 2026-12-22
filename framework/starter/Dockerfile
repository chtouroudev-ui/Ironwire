# The application in an image of its own, without a shell, run by a user that is
# not root. `docker compose` builds it, since it needs the folder `framework` of
# Ironwire as a second context: see compose.yaml.
FROM rust:1-slim-trixie AS build
ARG IRONWIRE
WORKDIR /app
COPY --from=ironwire . ${IRONWIRE}/
COPY . .
RUN cargo build --release --locked \
 && mkdir /out \
 && cp target/release/starter ${IRONWIRE}/core-lib/libironwire_core.so /out/

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/ /app/
ENV HOST=0.0.0.0 PORT=8080 LOG_FORMAT=json
EXPOSE 8080
ENTRYPOINT ["/app/starter"]
