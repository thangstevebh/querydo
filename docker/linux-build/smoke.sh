#!/bin/sh
# Opens the release build on a virtual X screen drawn by Mesa on the CPU, with a home of its
# own, and saves a picture of the screen in target/linux-shots. Not the Mac's screen.
set -eu
out=/work/target/linux-shots
mkdir -p "$out"
export HOME
HOME=$(mktemp -d)
Xvfb :99 -screen 0 1400x900x24 >/dev/null 2>&1 &
export DISPLAY=:99
sleep 1
"/work/target/linux-$QD_ARCH/release/querydo" >"$out/$QD_ARCH-app.log" 2>&1 &
app=$!
sleep "${1:-15}"
xwd -root -silent | convert xwd:- "$out/$QD_ARCH-window.png"
if kill -0 "$app" 2>/dev/null; then
    echo "querydo is running"
    kill "$app"
else
    wait "$app" || echo "querydo exited with $?"
fi
