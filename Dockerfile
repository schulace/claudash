# claudash: dashboard server (and relay) in one static binary.
#
#   docker build -t claudash .
#   docker run -p 7700:7700 -v claudash-data:/data claudash
#
# The UI token is printed on first start and kept in /data/tokens.toml.

# ---- web UI ---------------------------------------------------------------
FROM oven/bun:1.4 AS web
WORKDIR /src/core/web
COPY core/web/package.json core/web/bun.lock ./
RUN bun install --frozen-lockfile
COPY core/web/ ./
RUN bun run build

# ---- binary (static, musl) ------------------------------------------------
FROM rust:1.100-alpine AS build
# musl-dev + build-base: the bundled SQLite is compiled from C.
RUN apk add --no-cache musl-dev build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY core/crates core/crates
COPY adapters adapters
# rust-embed bakes core/web/dist into the release binary.
COPY --from=web /src/core/web/dist core/web/dist
RUN cargo build --release --locked -p claudash \
 && cp target/release/claudash /claudash
RUN mkdir /data

# ---- runtime --------------------------------------------------------------
FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /claudash /claudash
# Owned by `nonroot` (65532): a new named volume copies this ownership, so
# the server can write it. Without it Docker creates /data as root.
COPY --from=build --chown=65532:65532 /data /data
ENV CLAUDASH_BIND=0.0.0.0:7700 \
    CLAUDASH_DATA_DIR=/data
VOLUME /data
EXPOSE 7700
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["/claudash", "health"]
ENTRYPOINT ["/claudash"]
CMD ["serve"]
