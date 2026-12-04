# Keep in sync with rust-toolchain.toml (single source of truth).
FROM rust:1.100 AS builder
WORKDIR /app
COPY . .
RUN cargo build --release --bin msingi-mcp-web

FROM ubuntu:24.04

RUN apt-get update && apt-get install -y \
  ca-certificates \
  && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/msingi-mcp-web /usr/local/bin/msingi-mcp-web

WORKDIR /app

ARG HOST="0.0.0.0"
ARG PORT="8055"

ENV BIND_ADDRESS="${HOST}:${PORT}"
ENV PORT=${PORT}

EXPOSE ${PORT}

CMD ["msingi-mcp-web"]
