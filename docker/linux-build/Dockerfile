# Builds querydo for Linux on a Mac. Ubuntu 22.04, so the app runs on 22.04 and later. One image per architecture: `scripts/linux.sh image arm64|x86_64`.
FROM ubuntu:22.04

ARG DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl git build-essential pkg-config cmake \
        libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
        libwayland-dev libx11-xcb-dev libxcb1-dev libvulkan1 mesa-vulkan-drivers \
        dbus dbus-x11 gnome-keyring libsecret-tools \
        xvfb xauth x11-apps imagemagick \
        openssh-client socat netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --profile minimal --default-toolchain 1.100.0 --component clippy,rustfmt \
    && cargo install cargo-deb --version 3.8.0 --locked \
    && rm -rf /opt/cargo/registry
# The container runs as the user of the Mac (scripts/linux.sh): ssh and the keyring want the user
# in /etc/passwd, and cargo writes its locks in /opt/cargo.
ARG UID=1000
ARG GID=1000
RUN (getent group "$GID" >/dev/null || groupadd -g "$GID" builder) \
    && useradd -m -u "$UID" -g "$GID" -s /bin/sh builder \
    && chmod -R a+rwX /opt/cargo

# The .rpm and the .AppImage. The runtime is the part of an AppImage that mounts the rest;
# its release of 2025-11-08 needs no libfuse2, which Fedora and Ubuntu leave out.
ARG TARGETARCH
RUN apt-get update && apt-get install -y --no-install-recommends squashfs-tools \
    && rm -rf /var/lib/apt/lists/* \
    && cargo install cargo-generate-rpm --version 0.21.1 --locked \
    && rm -rf /opt/cargo/registry && chmod -R a+rwX /opt/cargo \
    && case "$TARGETARCH" in \
        arm64) arch=aarch64 sum=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;; \
        amd64) arch=x86_64 sum=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;; \
    esac \
    && curl --proto '=https' --tlsv1.2 -sSfL -o /opt/appimage-runtime \
        "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" \
    && echo "$sum  /opt/appimage-runtime" | sha256sum -c -

# scripts/linux.sh mounts the repo at /work: the script runs from there, so a change to it needs
# no new image.
WORKDIR /work
ENTRYPOINT ["/work/docker/linux-build/inside.sh"]
