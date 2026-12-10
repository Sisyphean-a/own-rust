# 构建上下文必须是仓库根目录，以便访问 workspace Cargo.toml 与 lockfile。
FROM rust:1-slim-bookworm AS builder
WORKDIR /app
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY syncclipboard ./syncclipboard
RUN cargo build --release --locked --bin syncclipboard-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/syncclipboard-server /usr/local/bin/syncclipboard-server
EXPOSE 5033
VOLUME ["/app/data"]
ENTRYPOINT ["syncclipboard-server", "--content-root", "/app/data"]
