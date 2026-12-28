FROM rust:1.100.1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml ./
COPY crates/nacho-contracts/Cargo.toml crates/nacho-contracts/
COPY crates/nacho-contracts/src crates/nacho-contracts/src
COPY crates/nacho-workspace/Cargo.toml crates/nacho-workspace/
COPY crates/nacho-workspace/src crates/nacho-workspace/src
COPY plugins/runtime-cloudflare/sandboxd/Cargo.* plugins/runtime-cloudflare/sandboxd/
COPY plugins/runtime-cloudflare/sandboxd/src plugins/runtime-cloudflare/sandboxd/src
RUN sed -i '/^members = \[/,/^\]/c members = ["crates/nacho-contracts", "crates/nacho-workspace"]' Cargo.toml
RUN cargo build --release --locked --target-dir target --manifest-path plugins/runtime-cloudflare/sandboxd/Cargo.toml

FROM rust:1.100.1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    git \
    ripgrep \
    jq \
    python3 \
    python3-pip \
    nodejs \
    npm \
    pkg-config \
    cmake \
    libssl-dev \
    ca-certificates \
    curl \
    zstd \
    clang \
    sqlite3 \
    fd-find \
    fzf \
    tmux \
    && ln -s /usr/bin/fdfind /usr/local/bin/fd \
    && rm -rf /var/lib/apt/lists/*
RUN mkdir -p /etc/apt/keyrings \
    && curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg -o /etc/apt/keyrings/githubcli-archive-keyring.gpg \
    && chmod go+r /etc/apt/keyrings/githubcli-archive-keyring.gpg \
    && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" > /etc/apt/sources.list.d/github-cli.list \
    && apt-get update \
    && apt-get install -y --no-install-recommends gh \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add clippy rustfmt \
    && rustup target add wasm32-unknown-unknown wasm32-wasip2
COPY --from=builder /src/target/release/nacho-sandboxd /usr/local/bin/nacho-sandboxd
RUN git config --system user.name Nacho \
    && git config --system user.email nacho@local \
    && git config --system push.autoSetupRemote true \
    && git config --system init.defaultBranch main \
    && git config --global init.defaultBranch main
RUN mkdir -p /workspace /cache/cargo /persist /home/user && ln -s /workspace /home/user/workspace
ENV NACHO_SANDBOX_PORT=8080 \
    NACHO_WORKSPACE_DIR=/workspace \
    NACHO_PERSIST_DIR=/persist \
    NACHO_TMP_DIR=/tmp \
    CARGO_HOME=/cache/cargo \
    CARGO_BUILD_JOBS=2 \
    CARGO_PROFILE_DEV_DEBUG=0 \
    RUSTUP_HOME=/usr/local/rustup \
    PATH="/cache/cargo/bin:/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
WORKDIR /workspace
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/nacho-sandboxd"]
