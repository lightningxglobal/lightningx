FROM rust:slim-bookworm AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends clang libclang-dev pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

COPY --from=aeron-wrapper Cargo.toml build.rs /aeron-wrapper/
COPY --from=aeron-wrapper src /aeron-wrapper/src
COPY --from=aeron-vendor . /aeron-wrapper/vendor
COPY --from=aeron-prebuilt . /aeron-wrapper/pre-built
COPY Cargo.toml Cargo.lock ./
COPY libs ./libs
COPY services ./services
COPY tools ./tools
COPY legacy ./legacy
COPY test-suite ./test-suite
COPY migrations ./migrations
RUN cargo build --release --locked --bin exchange-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates libssl3 && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/exchange-server /usr/local/bin/exchange-server
COPY --from=builder /app/migrations /migrations

EXPOSE 3000
CMD ["exchange-server"]
