#!/bin/sh
# Builds target/bundle/querydo.app for Intel and Apple silicon Macs: the app and the command line
# tool qd, each one universal binary made with lipo from the two release builds, Info.plist, the
# icon and the notices of the libraries and fonts inside.
# Needs cargo-about (`cargo install cargo-about --locked --features cli`) and both Rust targets
# (`rustup target add x86_64-apple-darwin aarch64-apple-darwin`).
set -eu

cd "$(dirname "$0")/.."
targets="x86_64-apple-darwin aarch64-apple-darwin"
app=target/bundle/querydo.app

if ! command -v cargo-about >/dev/null 2>&1; then
    echo "bundle-macos: cargo-about is missing; run: cargo install cargo-about --locked --features cli" >&2
    exit 1
fi
for target in $targets; do
    if ! rustup target list --installed | grep -qx "$target"; then
        echo "bundle-macos: the Rust target $target is missing; run: rustup target add $target" >&2
        exit 1
    fi
done

version=$(cargo pkgid -p qd-desktop | sed 's/.*[#@]//')
commit=$(git rev-parse --short=7 HEAD)
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    commit="$commit-dirty"
fi
built=$(date +%Y-%m-%d)

# The compiler writes the paths of the sources into the binaries, and with them the login name of
# whoever builds. The last match counts, so the repository comes after the home folder. This variable
# takes a path with a space in it; RUSTFLAGS does not.
flags=$(printf '%s\037%s' "--remap-path-prefix=$HOME=/build" "--remap-path-prefix=$PWD=/querydo")

echo "bundle-macos: querydo $version ($commit), $built"
QD_COMMIT="$commit" QD_BUILD_DATE="$built" CARGO_ENCODED_RUSTFLAGS="$flags" \
    cargo build --release --locked -p qd-desktop -p qd-cli --target x86_64-apple-darwin \
    --target aarch64-apple-darwin

notices=$(mktemp)
trap 'rm -f "$notices"' EXIT
sh scripts/notices.sh "$notices"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for program in querydo qd; do
    lipo -create -output "$app/Contents/MacOS/$program" \
        "target/x86_64-apple-darwin/release/$program" "target/aarch64-apple-darwin/release/$program"
    archs=$(lipo -archs "$app/Contents/MacOS/$program")
    if [ "$archs" != "x86_64 arm64" ]; then
        echo "bundle-macos: $program holds $archs, not x86_64 and arm64" >&2
        exit 1
    fi
    if grep -qaF "$HOME/" "$app/Contents/MacOS/$program"; then
        echo "bundle-macos: $program holds paths of $HOME" >&2
        exit 1
    fi
done
cp apps/desktop/assets/icon/querydo.icns "$app/Contents/Resources/querydo.icns"
cp "$notices" "$app/Contents/Resources/THIRD_PARTY_LICENSES.html"
chmod 644 "$app/Contents/Resources/THIRD_PARTY_LICENSES.html"

cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>querydo</string>
    <key>CFBundleExecutable</key>
    <string>querydo</string>
    <key>CFBundleIconFile</key>
    <string>querydo</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.thangstevebh.querydo</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>querydo</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF
plutil -lint -s "$app/Contents/Info.plist"

# A seal without an identity. The linker signs only the binaries, and macOS can call a downloaded
# app damaged when nothing seals its other files. qd first: the seal of the app covers the code
# beside its main program.
codesign --force --sign - --identifier io.github.thangstevebh.querydo.qd "$app/Contents/MacOS/qd"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

echo "bundle-macos: $app, $archs ($(du -sh "$app" | cut -f1))"
