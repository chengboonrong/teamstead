# From the repository root, build with --platform linux/amd64,linux/arm64.
FROM --platform=$BUILDPLATFORM tonistiigi/xx:1.7.0 AS xx
FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine AS build
COPY --from=xx / /
RUN apk add --no-cache clang lld cmake make musl-dev file
WORKDIR /build
COPY rust-toolchain.toml .
ARG TARGETARCH
ARG TARGETPLATFORM
RUN xx-apk add --no-cache musl-dev gcc && xx-cargo --setup-target-triple
COPY rust/app/ rust/app/
WORKDIR /build/rust/app
ENV CARGO_PROFILE_RELEASE_STRIP=symbols
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/rust/app/target,id=hr-lift-${TARGETARCH} \
    xx-cargo build --locked --release --bin teamstead && \
    cp target/$(xx-cargo --print-target-triple)/release/teamstead /teamstead && \
    xx-verify --static /teamstead && file /teamstead

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /teamstead /
ENTRYPOINT ["/teamstead"]
