# nuc-server in a container. Build from this folder:  docker compose build
# Game files, keys and tables are never built into the image: they are mounted when it runs.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY proto proto
COPY src src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home-dir /srv/nuc nuc \
    && mkdir -p /srv/nuc/server/data /srv/nuc/local /srv/nuc/cdn \
    && chown -R nuc /srv/nuc
COPY --from=build /src/target/release/nuc-server /usr/local/bin/nuc-server
WORKDIR /srv/nuc/server
COPY --chown=nuc news.json mail.json ./
USER nuc
# the same folder layout as outside, so every default path of the server holds:
#   /srv/nuc/local  keys, tables, patched bundles, reruns.json   (mounted read-only)
#   /srv/nuc/cdn    the CDN mirror                               (mounted read-only)
#   /srv/nuc/server/data  request log, and nuc.db when no DATABASE_URL is set
VOLUME /srv/nuc/server/data
EXPOSE 8443 8080
ENTRYPOINT ["nuc-server", "--host", "0.0.0.0"]
