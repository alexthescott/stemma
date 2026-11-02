# Stemma container image: one static-ish binary plus ffmpeg (for previews).
# Build:  docker build -t stemma .
# The image serves plain HTTP on 8080; put a TLS proxy (see docker-compose.yml) in front of it.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin stemma \
 && mkdir /data && chown stemma /data
COPY --from=build /src/target/release/stemma /usr/local/bin/stemma

ENV STEMMA_DATA_DIR=/data
USER stemma
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

# `stemma init` must be run once on a fresh volume (the server refuses to invent a store).
ENTRYPOINT ["stemma"]
CMD ["serve", "--bind", "0.0.0.0:8080", "--allow-remote"]
