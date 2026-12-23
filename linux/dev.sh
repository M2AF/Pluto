#!/usr/bin/env bash
# Runs a command in the Ubuntu 24.04 build container, with this project at /src.
#   linux/dev.sh cargo build -p pluto-linux -p pluto-guard
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
docker image inspect pluto-build:24.04 >/dev/null 2>&1 ||
  docker build -t pluto-build:24.04 - <"$root/linux/Dockerfile"
# Build output stays in Linux storage: faster than /mnt/c, and apart from Windows' target/.
cache="${XDG_CACHE_HOME:-$HOME/.cache}/pluto-build"
mkdir -p "$cache/target" "$cache/registry" "$cache/home"
# WebKit sandboxes pages with user namespaces, which Docker blocks by default.
exec docker run --rm --init --user "$(id -u):$(id -g)" --shm-size 1g \
  --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -e HOME=/home/dev -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS="${JOBS:-6}" \
  -v "$cache/home:/home/dev" -v "$cache/registry:/opt/cargo/registry" -v "$cache/target:/target" \
  -v "$root:/src" -w /src pluto-build:24.04 "$@"
