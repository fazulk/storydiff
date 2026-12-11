# syntax=docker/dockerfile:1

FROM rust:1.88-bookworm AS builder
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin storydiff \
    && cp target/release/storydiff /usr/local/bin/storydiff

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        chromium \
        ca-certificates \
        git \
        fontconfig \
        fonts-liberation \
        fonts-dejavu-core \
        fonts-noto-core \
        fonts-noto-color-emoji \
    && rm -rf /var/lib/apt/lists/* \
    && fc-cache -f \
    && useradd --create-home --shell /usr/sbin/nologin storydiff
COPY --from=builder /usr/local/bin/storydiff /usr/local/bin/storydiff
ENV STORYDIFF_CHROME=/usr/bin/chromium \
    STORYDIFF_NO_SANDBOX=1
USER storydiff
WORKDIR /work
ENTRYPOINT ["storydiff"]
