#!/bin/sh
# Writes the notices of the libraries and fonts querydo carries into one HTML file, for
# querydo.app (scripts/bundle-macos.sh) and the Linux packages (scripts/linux.sh).
#
#   scripts/notices.sh OUT [TARGET...]   libraries of these Rust targets; none: about.toml's
#   APPIMAGE_RUNTIME=1                   and those of the runtime the .AppImage starts with
#
# Needs cargo-about (`cargo install cargo-about --locked --features cli`).
set -eu

[ $# -ge 1 ] || { sed -n '2,8p' "$0"; exit 2; }
out=$1
shift
case "$out" in
    /*) ;;
    *) out="$PWD/$out" ;;
esac
cd "$(dirname "$0")/.."
if ! command -v cargo-about >/dev/null 2>&1; then
    echo "notices: cargo-about is missing; run: cargo install cargo-about --locked --features cli" >&2
    exit 1
fi
targets=""
for target in "$@"; do
    targets="$targets --target $target"
done

notices=$(mktemp)
fonts=$(mktemp)
trap 'rm -f "$notices" "$notices.full" "$fonts"' EXIT
# The whole workspace: qd comes along, with libraries that the app does not use.
cargo about generate --locked --fail --workspace -m Cargo.toml $targets -o "$notices" about.hbs

# The fonts the app carries (src/fonts.rs; PT Mono comes with macOS), after the libraries.
{
    printf '<h2 id="fonts">Fonts</h2>\n'
    printf '<p>querydo carries these fonts, for code and for the interface, each under its license below.</p>\n'
    printf '<ul class="licenses-list">\n'
    while IFS='|' read -r dir name source; do
        license=$(find "apps/desktop/assets/fonts/$dir" -maxdepth 1 \( -name 'OFL*' -o -name 'LICENSE*' \) | head -n 1)
        if [ -z "$license" ]; then
            echo "notices: no license for the font in $dir" >&2
            exit 1
        fi
        printf '<li class="license">\n<h3 id="font-%s">%s</h3>\n' "$dir" "$name"
        printf '<p class="used-by">From <a href="%s">%s</a></p>\n<pre>' "$source" "$source"
        LC_ALL=C sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' "$license"
        printf '</pre>\n</li>\n'
    done <<'FONTS'
cascadia-mono|Cascadia Mono|https://github.com/microsoft/cascadia-code
fira-mono|Fira Mono|https://github.com/mozilla/Fira
geist|Geist|https://github.com/vercel/geist-font
ibm-plex-mono|IBM Plex Mono|https://github.com/IBM/plex
ibm-plex-sans|IBM Plex Sans|https://github.com/IBM/plex
inter|Inter|https://github.com/rsms/inter
jetbrains-mono|JetBrains Mono|https://github.com/JetBrains/JetBrainsMono
mona-sans|Mona Sans|https://github.com/github/mona-sans
mona-sans-mono|Mona Sans Mono|https://github.com/github/mona-sans
source-code-pro|Source Code Pro|https://github.com/adobe-fonts/source-code-pro
FONTS
    printf '</ul>\n'
    [ -z "${APPIMAGE_RUNTIME:-}" ] || {
        printf '<h2 id="appimage">AppImage runtime</h2>\n'
        printf '<p>The file starts with the AppImage runtime, which carries these libraries, each under its license below.</p>\n'
        printf '<ul class="licenses-list">\n'
        while IFS='|' read -r file name source; do
            printf '<li class="license">\n<h3 id="appimage-%s">%s</h3>\n' "$file" "$name"
            printf '<p class="used-by">From <a href="%s">%s</a></p>\n<pre>' "$source" "$source"
            LC_ALL=C sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' \
                "apps/desktop/assets/linux/appimage-runtime/$file.txt"
            printf '</pre>\n</li>\n'
        done <<'RUNTIME'
type2-runtime|AppImage type2-runtime 20251108|https://github.com/AppImage/type2-runtime
libfuse|libfuse 3.15.0|https://github.com/libfuse/libfuse
squashfuse|squashfuse 0.5.2|https://github.com/vasi/squashfuse
zstd|Zstandard|https://github.com/facebook/zstd
zlib|zlib|https://github.com/madler/zlib
mimalloc|mimalloc|https://github.com/microsoft/mimalloc
musl|musl libc|https://musl.libc.org
RUNTIME
        printf '</ul>\n'
    }
} >"$fonts"
awk -v fonts="$fonts" '/<\/main>/ { while ((getline line < fonts) > 0) print line } { print }' \
    "$notices" >"$notices.full"
mv "$notices.full" "$out"
chmod 644 "$out"
