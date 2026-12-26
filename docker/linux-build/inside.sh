#!/bin/sh
# Runs in the build container (`scripts/linux.sh`). `test` reaches the databases of
# docker/compose.yml through the ports of the Mac, at the addresses the tests use by default;
# as on the Mac, the names of the services (postgres, sqlserver) mean nothing here, which tests
# of an SSH route rely on.
set -eu

forward() {
    for port in 55432 53306 53307 51433 56333 56334 57017 52222; do
        socat "TCP-LISTEN:$port,bind=127.0.0.1,fork,reuseaddr" \
            "TCP:host.docker.internal:$port" &
    done
}

# A session bus with an unlocked keyring, as a desktop login gives. The password is the
# container's own and guards nothing.
keyring() {
    eval "$(dbus-launch --sh-syntax)"
    export DBUS_SESSION_BUS_ADDRESS
    printf 'querydo-test' | gnome-keyring-daemon --unlock --components=secrets >/dev/null
}

# The files of the .rpm and the .AppImage as they are installed, from the last build. The
# programs lose their debug symbols, as cargo-deb does for the .deb.
release="${CARGO_TARGET_DIR:-/work/target}/release"
stage() {
    assets=/work/apps/desktop/assets
    rm -rf "$release/stage"
    install -d "$release/stage/usr/share/applications" "$release/stage/usr/share/querydo" \
        "$release/stage/usr/share/icons/hicolor/scalable/apps"
    for program in querydo qd; do
        install -D -m 755 -s "$release/$program" "$release/stage/usr/bin/$program"
    done
    install -m 644 "$assets/linux/querydo.desktop" "$release/stage/usr/share/applications/"
    install -m 644 "$assets/icon/querydo.svg" "$release/stage/usr/share/icons/hicolor/scalable/apps/"
    for size in 16 24 32 48 64 128 256 512; do
        install -D -m 644 "$assets/icon/hicolor/${size}x$size/querydo.png" \
            "$release/stage/usr/share/icons/hicolor/${size}x$size/apps/querydo.png"
    done
    install -m 644 "$release/THIRD_PARTY_LICENSES.html" "$release/stage/usr/share/querydo/"
}

command=${1:-}
[ $# -gt 0 ] && shift
case "$command" in
    build)
        exec cargo build --release --locked -p qd-cli -p qd-desktop "$@"
        ;;
    test)
        forward
        keyring
        # With full debug info each test program of the app takes several GB to link, more
        # than Docker Desktop has beside the databases; lines are enough for a backtrace.
        export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}"
        # Two links at once can still run out of memory: what was built stays, one job ends it.
        cargo test --locked --no-run "$@" || CARGO_BUILD_JOBS=1 cargo test --locked --no-run "$@"
        exec cargo test --locked "$@"
        ;;
    oo7-build)
        # The profile of test, so the two share what they build. scripts/linux.sh runs the
        # program in fedora:45 (docker/linux-build/oo7.sh).
        export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}"
        out="${CARGO_TARGET_DIR:-/work/target}/oo7"
        rm -rf "$out"
        mkdir -p "$out"
        cargo test --locked --no-run -p qd-store --test secret_service 2>"$out/build.log" \
            || { cat "$out/build.log" >&2; exit 1; }
        cp "$(sed -n 's/.*Executable .*(\(.*\))$/\1/p' "$out/build.log" | tail -1)" \
            "$out/secret_service"
        ;;
    clippy)
        exec cargo clippy --locked --workspace --all-targets "$@" -- -D warnings
        ;;
    smoke)
        keyring
        exec /work/docker/linux-build/smoke.sh "$@"
        ;;
    deb)
        exec cargo deb --no-build -p qd-desktop "$@"
        ;;
    rpm)
        stage
        exec cargo generate-rpm -p apps/desktop --target-dir "${CARGO_TARGET_DIR:-target}" "$@"
        ;;
    appimage)
        stage
        app="$release/stage"
        install -m 755 /work/apps/desktop/assets/linux/AppRun "$app/AppRun"
        # An AppImage has its entry and its icon at the top too, where desktops look for them.
        cp "$app/usr/share/applications/querydo.desktop" "$app/"
        cp "$app/usr/share/icons/hicolor/256x256/apps/querydo.png" "$app/"
        ln -s querydo.png "$app/.DirIcon"
        version=$(cargo pkgid -p qd-desktop | sed 's/.*[#@]//')
        out="${CARGO_TARGET_DIR:-/work/target}/appimage"
        file="$out/querydo-$version-$(uname -m).AppImage"
        mkdir -p "$out"
        mksquashfs "$app" "$file.squashfs" -noappend -root-owned -no-progress -quiet \
            -b 1M -comp zstd -Xcompression-level 19
        cat /opt/appimage-runtime "$file.squashfs" >"$file"
        rm "$file.squashfs"
        chmod 755 "$file"
        echo "$file"
        ;;
    *)
        exec "$command" "$@"
        ;;
esac
