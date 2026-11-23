# dash: dashboard server (and relay) in one static binary.
#
#   docker build -t dash .
#   docker run -p 7700:7700 -v dash-data:/data dash
#
# The UI token is printed on first start and kept in /data/tokens.toml.

# ---- web UI ---------------------------------------------------------------
FROM oven/bun:1.4 AS web
WORKDIR /src/web
COPY web/package.json web/bun.lock ./
RUN bun install --frozen-lockfile
COPY web/ ./
RUN bun run build

# ---- binary (static, musl) ------------------------------------------------
FROM rust:1.100-alpine AS build
# musl-dev + build-base: the bundled SQLite is compiled from C.
RUN apk add --no-cache musl-dev build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY crates crates
# rust-embed bakes web/dist into the release binary.
COPY --from=web /src/web/dist web/dist
RUN cargo build --release --locked -p dash \
 && cp target/release/dash /dash
RUN mkdir /data

# ---- runtime --------------------------------------------------------------
FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /dash /dash
# Owned by `nonroot` (65532): a new named volume copies this ownership, so
# the server can write it. Without it Docker creates /data as root.
COPY --from=build --chown=65532:65532 /data /data
ENV DASH_BIND=0.0.0.0:7700 \
    DASH_DATA_DIR=/data
VOLUME /data
EXPOSE 7700
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["/dash", "health"]
ENTRYPOINT ["/dash"]
CMD ["serve"]
