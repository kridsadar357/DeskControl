# Multi-stage build for lightweight Linux rdesk-relay container
FROM rust:1-alpine AS builder

RUN apk add --no-cache musl-dev

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY crates/rdesk-core ./crates/rdesk-core
COPY crates/rdesk-relay ./crates/rdesk-relay
COPY crates/rdesk-app/Cargo.toml ./crates/rdesk-app/Cargo.toml
COPY pwa ./pwa

# Provide minimal stub for workspace member rdesk-app (not built here)
RUN mkdir -p crates/rdesk-app/src && echo "fn main() {}" > crates/rdesk-app/src/main.rs

RUN cargo build --release --locked -p rdesk-relay && \
    strip /app/target/release/rdesk-relay

FROM alpine:3.21

RUN adduser -D -u 10001 rdesk

COPY --from=builder /app/target/release/rdesk-relay /usr/local/bin/rdesk-relay

USER rdesk
EXPOSE 7480

ENV RDESK_RELAY_BIND=0.0.0.0:7480
ENV RUST_LOG=info

ENTRYPOINT ["/usr/local/bin/rdesk-relay"]
