# Development environment matching CI: Rust stable with rustfmt and clippy.
# Used by .devcontainer and `make docker-check`.
FROM rust:1-slim

RUN rustup component add rustfmt clippy \
    && apt-get update \
    && apt-get install -y --no-install-recommends make procps python3 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /work
