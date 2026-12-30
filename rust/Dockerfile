# From the repository root, build with --platform linux/amd64,linux/arm64.
FROM --platform=$BUILDPLATFORM tonistiigi/xx:1.7.0 AS xx
FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine AS rust

FROM rust AS build
COPY --from=xx / /
RUN apk add --no-cache clang lld cmake make musl-dev file
WORKDIR /build
COPY rust-toolchain.toml .
ARG TARGETARCH
ARG TARGETPLATFORM
RUN xx-apk add --no-cache musl-dev gcc && xx-cargo --setup-target-triple
COPY rust/app/ rust/app/
COPY site/connect.css site/connect.js site/
WORKDIR /build/rust/app
ENV CARGO_PROFILE_RELEASE_STRIP=symbols
# Every checkout on a machine shares this target cache, and Cargo compares file times, not
# contents. The touch makes it rebuild the app. The lock makes a parallel build wait before
# its touch; otherwise the other build's binary would look newer and be reused.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/rust/app/target,id=hr-lift-${TARGETARCH},sharing=locked \
    touch src/main.rs && \
    xx-cargo build --locked --release --bin teamstead && \
    cp target/$(xx-cargo --print-target-triple)/release/teamstead /teamstead && \
    xx-verify --static /teamstead && file /teamstead

# The licences of everything in the image: Teamstead's own, the crates linked into
# the binary, and the Rust standard library with musl.
FROM rust AS licences
ARG BUILDARCH
# cargo-about 0.9.3 release binaries, pinned by checksum.
RUN case "$BUILDARCH" in \
      amd64) triple=x86_64-unknown-linux-musl \
             sum=3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4 ;; \
      arm64) triple=aarch64-unknown-linux-musl \
             sum=eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e ;; \
      *) echo "no cargo-about binary for $BUILDARCH" >&2; exit 1 ;; \
    esac && \
    wget -q -O /tmp/cargo-about.tar.gz \
      "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/cargo-about-0.9.3-$triple.tar.gz" && \
    echo "$sum  /tmp/cargo-about.tar.gz" | sha256sum -c - && \
    tar -xzf /tmp/cargo-about.tar.gz -C /tmp && \
    mv "/tmp/cargo-about-0.9.3-$triple/cargo-about" /usr/local/bin/
WORKDIR /build
COPY rust/about.toml rust/about.hbs ./
COPY rust/app/ app/
# cargo-about only warns when a clarification in about.toml no longer matches its
# file, so any output on stderr fails the build. The registry cache is this stage's
# own: cargo's lock is outside the mount, so parallel stages could race on unpacking.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=cargo-registry-licences \
    mkdir /licenses && \
    cargo fetch --locked --manifest-path app/Cargo.toml && \
    status=0 && \
    cargo-about generate --frozen --fail -c about.toml -m app/Cargo.toml \
      -o /licenses/CRATE_LICENSES.txt about.hbs 2> about.log || status=$?; \
    cat about.log >&2; [ "$status" -eq 0 ] && [ ! -s about.log ]
RUN cp /usr/local/rustup/toolchains/*/share/doc/rust/COPYRIGHT-library.html \
      /licenses/RUST_LIBRARY_LICENSES.html
COPY LICENSE THIRD_PARTY_NOTICES.md /licenses/
COPY LICENSES/ /licenses/LICENSES/

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=licences /licenses/ /licenses/
COPY --from=build /teamstead /
ENTRYPOINT ["/teamstead"]
