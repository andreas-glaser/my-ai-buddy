# check=skip=InvalidDefaultArgInFrom
# Toolchain image: pinned Rust, the Linux build dependencies, and the AppImage
# packaging tools, all installed by the same script CI runs. Every pin is a
# build argument with no default, so a build that skips versions.env fails
# instead of drifting.
ARG UBUNTU_IMAGE
FROM ${UBUNTU_IMAGE}

ARG RUSTUP_INIT_VERSION
ARG RUSTUP_SHA256_LINUX_AMD64
ARG RUSTUP_SHA256_LINUX_ARM64
ARG APPIMAGE_RUNTIME_VERSION
ARG APPIMAGE_RUNTIME_SHA256_LINUX_AMD64
ARG APPIMAGE_RUNTIME_SHA256_LINUX_ARM64

ENV TZ=UTC RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH

COPY rust-toolchain.toml docker/toolchain/install.sh /tmp/toolchain/
# The container runs as an unprivileged user, so the Rust install is made
# world-writable for it.
RUN sh /tmp/toolchain/install.sh /tmp/toolchain \
    && rm -rf /tmp/toolchain \
    && chmod -R a+rwX /opt/rustup /opt/cargo
