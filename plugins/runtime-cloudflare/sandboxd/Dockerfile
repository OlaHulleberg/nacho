FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml clippy.toml ./
COPY src ./src
RUN cargo build --release

FROM rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    git \
    ripgrep \
    jq \
    python3 \
    python3-pip \
    nodejs \
    npm \
    pkg-config \
    libssl-dev \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/nacho-sandboxd /usr/local/bin/nacho-sandboxd
RUN mkdir -p /workspace /cache/cargo
ENV NACHO_SANDBOX_PORT=8080 \
    NACHO_WORKSPACE_DIR=/workspace \
    CARGO_HOME=/cache/cargo \
    RUSTUP_HOME=/usr/local/rustup \
    PATH="/cache/cargo/bin:/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
WORKDIR /workspace
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/nacho-sandboxd"]
