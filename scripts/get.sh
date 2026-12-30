#!/bin/sh
# Downloads the newest LitEnv release, checks its SHA-256 and runs the installer in it. No root needed.
#   curl -fsSL https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.sh | sh
# A given version instead of the newest one: LITENV_VERSION=0.1.0 in front of `sh`.
set -eu

main() {
    api=https://api.github.com/repos/arrazymuhammad/litenv/releases
    case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) echo "LitEnv has no build for $(uname -m)" >&2; exit 1 ;;
    esac
    if [ -n "${LITENV_VERSION:-}" ]; then
        release=$(curl -fsSL "$api/tags/v$LITENV_VERSION")
    else
        # "latest" skips pre-releases, and there may be nothing else yet.
        release=$(curl -fsSL "$api/latest" 2>/dev/null || curl -fsSL "$api?per_page=1")
    fi
    url=$(printf '%s' "$release" |
        grep -o "https://github.com/[^\"]*/litenv-[^\"/]*-linux-$arch\.tar\.gz\"" | head -n 1 | tr -d '"')
    [ -n "$url" ] || { echo "the release has no Linux $arch package" >&2; exit 1; }
    name=${url##*/}

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    echo "downloading $name"
    curl -fsSL "$url" -o "$work/$name"
    curl -fsSL "$url.sha256" -o "$work/$name.sha256"
    (cd "$work" && sha256sum -c "$name.sha256" >/dev/null) ||
        { echo "checksum mismatch for $name; nothing was installed" >&2; exit 1; }
    mkdir "$work/unpacked"
    tar -xzf "$work/$name" -C "$work/unpacked"
    sh "$work/unpacked/install.sh"
}

# Nothing runs until the whole script has arrived.
main
