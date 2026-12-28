#!/bin/sh
# Copies the release build's Cargo target caches (the hr-lift-<arch> cache mounts in
# rust/Dockerfile) between the current buildx builder and DIR/<arch>, which actions/cache
# keeps. A fresh CI builder then compiles only Teamstead, not every dependency again.
# Usage: sh .github/buildkit-cache.sh load|save DIR ARCH...
set -eu
mode=$1 dir=$2
shift 2
# The build stage's own image, so nothing new is pulled.
image=$(sed -n 's/^FROM --platform=$BUILDPLATFORM \(rust:[^ ]*\) AS rust$/\1/p' rust/Dockerfile)
test -n "$image"
# A cache mount is not part of BuildKit's step cache key, so without the ARCH build
# argument the second architecture would reuse the first one's copy step. (--no-cache
# would also give the step an empty cache mount.)
for arch in "$@"; do
  case "$arch" in amd64|arm64) ;; *) echo "unknown architecture: $arch" >&2; exit 2 ;; esac
  mount="type=cache,target=/target,id=hr-lift-$arch,sharing=locked"
  case "$mode" in
    load)
      if [ ! -d "$dir/$arch" ]; then echo "no saved cache for $arch"; continue; fi
      docker buildx build --build-arg "ARCH=$arch" --progress plain --output type=cacheonly -f - "$dir/$arch" <<EOF
FROM $image
ARG ARCH
RUN --mount=type=bind,target=/seed --mount=$mount cp -a /seed/. /target/ && du -sh /target
EOF
      ;;
    save)
      rm -rf "${dir:?}/$arch"
      docker buildx build --build-arg "ARCH=$arch" --progress plain --output "type=local,dest=$dir/$arch" -f - "$(mktemp -d)" <<EOF
FROM $image AS copy
ARG ARCH
RUN --mount=$mount cp -a /target /out && du -sh /out
FROM scratch
COPY --from=copy /out /
EOF
      ;;
    *) echo "usage: sh .github/buildkit-cache.sh load|save DIR ARCH..." >&2; exit 2 ;;
  esac
done
