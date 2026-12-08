#!/bin/sh
# Installs everything a build and an AppImage package need on Ubuntu 24.04, as
# root, for the host architecture (x86_64 or aarch64). The toolchain image and
# CI both run this, so the two cannot drift. The caller exports RUSTUP_HOME,
# CARGO_HOME, and the pins from versions.env; the argument is the directory
# holding rust-toolchain.toml.
set -eu
: "${RUSTUP_INIT_VERSION:?from versions.env}" "${APPIMAGE_RUNTIME_VERSION:?from versions.env}"
: "${RUSTUP_HOME:?}" "${CARGO_HOME:?}"

case "$(uname -m)" in
x86_64)
    arch=x86_64
    rustup_sha=${RUSTUP_SHA256_LINUX_AMD64:?from versions.env}
    runtime_sha=${APPIMAGE_RUNTIME_SHA256_LINUX_AMD64:?from versions.env}
    ;;
aarch64)
    arch=aarch64
    rustup_sha=${RUSTUP_SHA256_LINUX_ARM64:?from versions.env}
    runtime_sha=${APPIMAGE_RUNTIME_SHA256_LINUX_ARM64:?from versions.env}
    ;;
*)
    echo "unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

fetch() { # url, destination, sha256
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --max-time 300 -o "$2" "$1"
    echo "$3  $2" | sha256sum -c -
}

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends \
    ca-certificates curl build-essential pkg-config file python3 \
    squashfs-tools librsvg2-bin \
    libgtk-3-dev libayatana-appindicator3-dev \
    libasound2-dev \
    libx11-dev libxi-dev libxtst-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libxcursor-dev libxrandr-dev libgl1-mesa-dev libegl1-mesa-dev libwayland-dev
rm -rf /var/lib/apt/lists/*

# The runtime is prepended to the squashfs image, so it must match the arch.
mkdir -p /opt/appimage
fetch "https://github.com/AppImage/type2-runtime/releases/download/${APPIMAGE_RUNTIME_VERSION}/runtime-${arch}" \
    "/opt/appimage/runtime-${arch}" "$runtime_sha"
chmod 0644 "/opt/appimage/runtime-${arch}"

fetch "https://static.rust-lang.org/rustup/archive/${RUSTUP_INIT_VERSION}/${arch}-unknown-linux-gnu/rustup-init" \
    /tmp/rustup-init "$rustup_sha"
chmod +x /tmp/rustup-init
/tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain none
rm /tmp/rustup-init
cd "$1"
"${CARGO_HOME}/bin/rustup" toolchain install
"${CARGO_HOME}/bin/rustup" show active-toolchain
