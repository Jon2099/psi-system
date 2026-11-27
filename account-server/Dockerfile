FROM rust:1.98-bookworm AS build
WORKDIR /build
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --locked --release -j 3 -p account-api && cp target/release/account-api /account-api

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /account-api /usr/local/bin/account-api
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["account-api"]
