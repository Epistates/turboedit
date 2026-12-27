# syntax=docker/dockerfile:1
FROM rust:1.101-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock README.md ./
COPY crates/ crates/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    cargo build --release --locked -j 2 -p turboedit-server --bin turboedit --no-default-features \
    && cp target/release/turboedit /usr/local/bin/turboedit

FROM golang:1.27-bookworm
COPY --from=builder /usr/local/bin/turboedit /usr/local/bin/turboedit
RUN groupadd --gid 10001 runner && useradd --uid 10001 --gid runner --no-create-home runner \
    && install -d -o runner -g runner -m 0700 /workspace
ENV HOME=/tmp/home GOCACHE=/tmp/go-build GOPATH=/tmp/go GOTOOLCHAIN=local GOPROXY=off GOMAXPROCS=2
WORKDIR /workspace
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/turboedit"]
