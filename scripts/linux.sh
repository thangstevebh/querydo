#!/bin/sh
# Builds and checks querydo for Linux in a container on the Mac.
#
#   scripts/linux.sh image  arm64|x86_64          build the container image once
#   scripts/linux.sh build  arm64|x86_64          qd and querydo, release, in target/linux-<arch>
#   scripts/linux.sh test   arm64|x86_64 [args]   cargo test against docker/compose.yml
#   scripts/linux.sh clippy arm64|x86_64
#   scripts/linux.sh smoke  arm64|x86_64          open the app on a virtual screen, take a picture
#   scripts/linux.sh deb    arm64|x86_64          the .deb of the last build, with the notices
#                                                 (scripts/notices.sh, cargo-about on the Mac)
#   scripts/linux.sh rpm      arm64|x86_64        the .rpm for Fedora, as deb
#   scripts/linux.sh appimage arm64|x86_64        the .AppImage for the others, as deb
#   scripts/linux.sh oo7      arm64|x86_64 [args] the keyring tests of qd-store on oo7, the
#                                                 keyring of Fedora from 45, in fedora:45
#
# JOBS sets cargo's jobs: default 4, the CPUs Docker Desktop has, and 2 for test, whose
# links ran out of memory with 4.
set -eu

[ $# -ge 2 ] || { sed -n '2,18p' "$0"; exit 2; }
command=$1
arch=$2
shift 2
case "$arch" in
    arm64) platform=linux/arm64 triple=aarch64-unknown-linux-gnu ;;
    x86_64) platform=linux/amd64 triple=x86_64-unknown-linux-gnu ;;
    *) echo "arch is arm64 or x86_64, not $arch" >&2; exit 2 ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
image="querydo-linux-build:$arch"

if [ "$command" = image ]; then
    exec docker build --platform "$platform" -t "$image" \
        --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" "$root/docker/linux-build"
fi

case "$command" in
    deb | rpm | appimage)
        # Where cargo-deb reads the asset target/release/THIRD_PARTY_LICENSES.html of apps/desktop,
        # and the other two pick it up.
        mkdir -p "$root/target/linux-$arch/release"
        [ "$command" = appimage ] && export APPIMAGE_RUNTIME=1
        sh "$root/scripts/notices.sh" "$root/target/linux-$arch/release/THIRD_PARTY_LICENSES.html" "$triple"
        ;;
esac

jobs=${JOBS:-4}
[ "$command" = test ] && jobs=${JOBS:-2}
# An x86_64 container on an arm64 Mac is emulated: tests that measure time get longer
# (crates/qd-driver/src/time_limit.rs).
emulated=0
[ "$arch" = x86_64 ] && [ "$(uname -m)" = arm64 ] && emulated=1
mkdir -p "$root/target/linux-cargo-registry"
# As the user of the Mac, not root: root writes into a read-only folder, and the tests of a
# failed write need that write to fail.
build_container() {
    docker run --rm --platform "$platform" \
        --user "$(id -u):$(id -g)" -e HOME=/home/builder \
        -v "$root:/work" \
        -v "$root/target/linux-cargo-registry:/opt/cargo/registry" \
        -e CARGO_TARGET_DIR="/work/target/linux-$arch" \
        -e CARGO_BUILD_JOBS="$jobs" -e RUST_BACKTRACE \
        -e QD_ARCH="$arch" \
        -e QD_TEST_EMULATED="$emulated" \
        "$image" "$@"
}

if [ "$command" = oo7 ]; then
    build_container oo7-build
    exec docker run --rm --platform "$platform" -e RUST_BACKTRACE \
        -v "$root/target/linux-$arch/oo7:/tests:ro" \
        -v "$root/docker/linux-build/oo7.sh:/oo7.sh:ro" \
        fedora:45 sh /oo7.sh "$@"
fi
build_container "$command" "$@"
