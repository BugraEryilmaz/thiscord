#!/usr/bin/env bash
# Build the production backend and voice-bot executables inside the pinned
# Ubuntu 24.04 build image, so their glibc and shared-library requirements do
# not depend on the runner host. The VPS deploy script checks them with ldd.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
out=${1:?Usage: build-backend-binaries.sh OUTPUT_DIRECTORY}
: "${CARGO_TARGET_DIR:?Select the CI Cargo cache before building}"
docker info >/dev/null
toolchain=$(python3 -c 'import tomllib; print(tomllib.load(open("rust-toolchain.toml", "rb"))["toolchain"]["channel"])')
# Same content-addressed image as scripts/build-linux-installer.sh.
image="thiscord-linux-installer:$(cat "$root/infra/ci/linux-installer.Dockerfile" "$root/rust-toolchain.toml" | sha256sum | cut -c1-32)"
docker build --build-arg "RUST_VERSION=$toolchain" -t "$image" -f "$root/infra/ci/linux-installer.Dockerfile" "$root/infra/ci"
mkdir -p "$CARGO_TARGET_DIR" "$out"
# THISCORD_API_URL is deliberately not passed: production server builds have
# always used the binaries' built-in defaults.
docker run --rm --init --user "$(id -u):$(id -g)" \
    --mount "type=bind,source=$root,target=/workspace" \
    --mount "type=bind,source=$CARGO_TARGET_DIR,target=/cache" \
    -e HOME=/tmp -e CARGO_HOME=/cache/cargo-home -e CARGO_TARGET_DIR=/cache/target \
    -e CARGO_BUILD_BUILD_DIR=/cache/target \
    -e CARGO_INCREMENTAL=0 \
    -e "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}" \
    "$image" bash -euo pipefail -c '
        cargo build -p thiscord-backend --bin thiscord-backend --release --locked
        cargo build -p thiscord-frontend --features voice-bot --bin thiscord-voice-bot --release --locked
    '
install -m 0755 "$CARGO_TARGET_DIR/target/release/thiscord-backend" "$out/thiscord-backend"
install -m 0755 "$CARGO_TARGET_DIR/target/release/thiscord-voice-bot" "$out/thiscord-voice-bot"
