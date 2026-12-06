# 本机 Docker 打包用的多目标 Dockerfile：依次构建 account / business / finance / agent。
# 与树莓派发布用的 offline.Dockerfile 等价，只是改为从 crates.io 取依赖。
#   docker build -f 本地部署/release.Dockerfile --target account -t psi-release-account:local .
# 构建上下文是仓库根目录。

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl tzdata \
    && rm -rf /var/lib/apt/lists/*

FROM rust:1.98-bookworm AS rust-deps
WORKDIR /build
ARG JOBS=1
ENV CARGO_TARGET_DIR=/build/release-target

FROM rust-deps AS account-build
COPY account-server /build/account-server
WORKDIR /build/account-server
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/release-target-account \
    CARGO_TARGET_DIR=/build/release-target-account cargo build --locked --release -j ${JOBS} -p account-api \
    && cp /build/release-target-account/release/account-api /account-api

FROM rust-deps AS business-build
COPY psi-server /build/psi-server
COPY finance-server/trade-scan /build/finance-server/trade-scan
COPY finance-server/proto /build/finance-server/proto
COPY account-server/proto /build/account-server/proto
COPY account-server/crates/mcp-transport /build/account-server/crates/mcp-transport
WORKDIR /build/psi-server
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/release-target-business \
    CARGO_TARGET_DIR=/build/release-target-business cargo build --locked --release -j ${JOBS} \
      -p psi-api -p psi-worker -p psi-migrate \
    && mkdir /out \
    && cp /build/release-target-business/release/psi-api /build/release-target-business/release/psi-worker \
          /build/release-target-business/release/psi-migrate /out/

FROM rust-deps AS finance-build
COPY finance-server /build/finance-server
COPY payment-server /build/payment-server
COPY account-server/proto /build/account-server/proto
COPY account-server/crates/mcp-transport /build/account-server/crates/mcp-transport
WORKDIR /build/finance-server
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/release-target-finance \
    CARGO_TARGET_DIR=/build/release-target-finance cargo build --locked --release -j ${JOBS} \
    && cp /build/release-target-finance/release/finance-server /finance-server

FROM rust-deps AS agent-source
COPY psi-agent /build/psi-agent
COPY account-server /build/account-server
WORKDIR /build/psi-agent

FROM agent-source AS agent-build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/release-target-agent \
    CARGO_TARGET_DIR=/build/release-target-agent cargo build --locked --release -j ${JOBS} -p psi-agent-service \
    && cp /build/release-target-agent/release/psi-agent-service /psi-agent-service

FROM agent-source AS agent-tests
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/release-target-agent \
    CARGO_TARGET_DIR=/build/release-target-agent cargo test --locked --release -j ${JOBS} \
    -- --test-threads=1

FROM runtime AS account
COPY --from=account-build /account-api /usr/local/bin/account-api
USER 65532:65532
ENTRYPOINT ["account-api"]

FROM runtime AS business
COPY --from=business-build /out/ /usr/local/bin/
USER 65532:65532
CMD ["psi-api"]

FROM runtime AS finance
COPY --from=finance-build /finance-server /usr/local/bin/finance-server
USER 65532:65532
ENTRYPOINT ["finance-server"]
CMD ["serve"]

FROM runtime AS agent
COPY --from=agent-build /psi-agent-service /usr/local/bin/psi-agent-service
USER 65532:65532
ENTRYPOINT ["psi-agent-service"]
