# 多阶段构建：Rust 静态二进制 + 最小运行时
FROM rust:1.83-slim AS builder
WORKDIR /build
# 源码拷入（.dockerignore 排除 target/db 等）
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migration/schema.sql ./migration/schema.sql
RUN cargo build --release

FROM debian:bookworm-slim AS runner
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /build/target/release/biaobaiqiang-rs /app/biaobaiqiang-rs
COPY public ./public
COPY words ./words
COPY migration/schema.sql ./migration/schema.sql
RUN mkdir -p /app/public/uploads /app/data
VOLUME ["/app/data", "/app/public/uploads"]
ENV UPLOAD_DIR=/app/public/uploads
ENV DATABASE_URL=file:/app/data/dev.db
EXPOSE 3000
HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
  CMD curl -fs http://localhost:3000/ || exit 1
CMD ["/app/biaobaiqiang-rs"]
