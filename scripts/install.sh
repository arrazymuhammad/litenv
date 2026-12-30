#!/bin/sh
# Copies litenv into ~/.local/bin. No root needed.
#   sh install.sh [--destination <folder>] [--uninstall]
set -eu
destination="$HOME/.local/bin"
uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
    --destination) destination="${2:?--destination needs a folder}"; shift 2 ;;
    --uninstall) uninstall=1; shift ;;
    *) echo "unknown option: $1" >&2; exit 1 ;;
    esac
done

if [ "$uninstall" = 1 ]; then
    rm -f "$destination/litenv"
    echo "removed $destination/litenv"
    echo 'Your LitEnv home (~/.litenv) was not touched; run "litenv purge" before uninstalling to remove it.'
    exit 0
fi

source="$(dirname "$0")/litenv"
[ -f "$source" ] || { echo "litenv is not next to this script ($(dirname "$0"))" >&2; exit 1; }
mkdir -p "$destination"
# Copy beside, then rename: a running litenv cannot be written over, but it can be replaced.
cp "$source" "$destination/.litenv.new"
chmod 755 "$destination/.litenv.new"
mv -f "$destination/.litenv.new" "$destination/litenv"
echo "installed $destination/litenv"
case ":$PATH:" in
*":$destination:"*) ;;
*) echo "$destination is not on your PATH yet. Log in again, or add it: export PATH=\"$destination:\$PATH\"" ;;
esac
