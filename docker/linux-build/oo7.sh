#!/bin/sh
# Runs in fedora:45 (`scripts/linux.sh oo7`): the keyring tests of qd-store, built in the build
# container, on oo7, the keyring of Fedora from 45, on a session bus of their own with
# the keyring unlocked, as a login with a password leaves it. The password is the container's
# own and guards nothing.
set -eu
dnf -q install -y --setopt=install_weak_deps=False oo7-daemon dbus-daemon dbus-tools libsecret \
    util-linux >/tmp/install.log 2>&1 || { cat /tmp/install.log >&2; exit 1; }
rpm -q oo7-daemon
# As root the daemon stops at once: it may not set the capabilities it asks for.
useradd -m tester
mkdir -p -m 700 /tmp/runtime
chown tester /tmp/runtime
exec runuser -u tester -- env HOME=/home/tester XDG_RUNTIME_DIR=/tmp/runtime QD_TEST_KEYRING=oo7 \
    RUST_BACKTRACE="${RUST_BACKTRACE:-}" dbus-run-session -- sh -c '
    printf querydo-test | /usr/libexec/oo7-daemon --login >/tmp/oo7.log 2>&1 &
    tries=0
    until dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
        org.freedesktop.DBus.NameHasOwner string:org.freedesktop.secrets 2>/dev/null \
        | grep -q "boolean true"; do
        tries=$((tries + 1))
        [ "$tries" -lt 100 ] || { cat /tmp/oo7.log >&2; exit 1; }
        sleep 0.1
    done
    exec /tests/secret_service "$@"' sh "$@"
