FROM rust:1.100.1-slim-bookworm AS builder
WORKDIR /src
COPY crates/nacho-contracts crates/nacho-contracts
COPY plugins/acp-remote/proxy plugins/acp-remote/proxy
RUN cargo build --manifest-path plugins/acp-remote/proxy/Cargo.toml --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/plugins/acp-remote/proxy/target/release/nacho-acp-proxy /usr/local/bin/nacho-acp-proxy
ENV NACHO_ACP_BIND=0.0.0.0
ENV NACHO_ACP_PORT=7430
EXPOSE 7430
ENTRYPOINT ["/usr/local/bin/nacho-acp-proxy"]
