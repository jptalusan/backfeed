# Build a static binary, then ship it on a distroless base.
FROM rust:1.100-slim AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends musl-tools pkg-config \
 && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-unknown-linux-musl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
# static/ holds the vendored htmx that src/web.rs pulls in with include_str!,
# so leaving it out breaks the build rather than just the page.
COPY static ./static
COPY src ./src
ENV CC_x86_64_unknown_linux_musl=musl-gcc
RUN cargo build --release --locked --target x86_64-unknown-linux-musl

FROM gcr.io/distroless/static:nonroot
COPY --from=builder /src/target/x86_64-unknown-linux-musl/release/backfeed /backfeed
ENV BACKFEED_BIND=0.0.0.0:8080 \
    BACKFEED_DATA_DIR=/data
VOLUME /data
EXPOSE 8080
USER nonroot:nonroot
HEALTHCHECK --interval=60s --timeout=5s CMD ["/backfeed", "--healthcheck"]
ENTRYPOINT ["/backfeed"]
