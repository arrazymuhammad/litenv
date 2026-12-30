#!/bin/sh
# Builds a Linux release archive and its SHA-256 file under dist/. Build on the oldest distribution to be
# supported: the program needs that glibc or a newer one.
#   sh scripts/package.sh            (needs pwsh for the license notices)
set -eu
cd "$(dirname "$0")/.."

case "$(uname -m)" in
x86_64) arch=x64 target=x86_64-unknown-linux-gnu ;;
aarch64) arch=arm64 target=aarch64-unknown-linux-gnu ;;
*) echo "no package for $(uname -m)" >&2; exit 1 ;;
esac
command -v pwsh >/dev/null || { echo "pwsh is needed for scripts/third-party.ps1" >&2; exit 1; }

# The remap keeps the name of the user who builds it out of the program.
RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=litenv" cargo build --release --locked

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
name="litenv-$version-linux-$arch"
stage="dist/$name"
rm -rf "$stage"
mkdir -p "$stage"
cp "${CARGO_TARGET_DIR:-target}/release/litenv" README.md LICENSE scripts/install.sh "$stage/"
pwsh -NoProfile -File scripts/third-party.ps1 -Out "$stage/THIRD-PARTY-LICENSES.txt" -Target "$target"
# The notices of the standard library ship with the toolchain that built the program.
cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$stage/RUST-STANDARD-LIBRARY.html"

tar -czf "dist/$name.tar.gz" -C "$stage" .
(cd dist && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
rm -rf "$stage"
echo "dist/$name.tar.gz"
cat "dist/$name.tar.gz.sha256"
