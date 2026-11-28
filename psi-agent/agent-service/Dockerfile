FROM rust:1.98-bookworm AS build
WORKDIR /build
COPY psi-agent ./psi-agent
COPY account-server/Cargo.toml account-server/Cargo.lock ./account-server/
COPY account-server/proto ./account-server/proto
COPY account-server/crates ./account-server/crates
COPY account-server/apps/api/Cargo.toml ./account-server/apps/api/Cargo.toml
RUN mkdir -p account-server/apps/api/src && touch account-server/apps/api/src/main.rs
WORKDIR /build/psi-agent
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/psi-agent/target \
    cargo build --locked --release -j 3 -p psi-agent-service \
    && cp target/release/psi-agent-service /psi-agent-service

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /psi-agent-service /usr/local/bin/psi-agent-service
USER 65532:65532
ENTRYPOINT ["psi-agent-service"]
