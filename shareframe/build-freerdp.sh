#!/usr/bin/env bash
# Builds xfreerdp with patches/freerdp/*.patch into PREFIX (default ~/.local/opt/freerdp-shareframe).
# The WinApps GUI uses PREFIX/bin/xfreerdp in RDP mode when it exists (via WinApps' FREERDP_COMMAND).
#
#   ./build-freerdp.sh [prefix]          (FREERDP_CMAKE_ARGS: extra cmake options, e.g. the AppImage build's)
#
# Patch: RemoteApp windows get a 5 px grab band inside their edges; the window manager resizes them
# and Windows follows live (stock xfreerdp only offers Windows' 1-2 px border, and sizes after release).
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
ver=$(cat "$here/patches/freerdp/BASE") # the FreeRDP release the patches are made against
prefix=${1:-$HOME/.local/opt/freerdp-shareframe}
src=${XDG_CACHE_HOME:-$HOME/.cache}/winapps-shareframe/freerdp-$ver

if [ ! -d "$src" ]; then
    git clone -q --depth 1 --branch "$ver" https://github.com/FreeRDP/FreeRDP.git "$src"
fi
git -C "$src" checkout -q -- .
for p in "$here"/patches/freerdp/0*.patch; do
    git -C "$src" apply "$p"
done
cmake -S "$src" -B "$src/build" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DWITH_CLIENT_SDL=OFF -DWITH_SERVER=OFF -DWITH_SAMPLE=OFF -DWITH_PROXY=OFF -DWITH_SHADOW=OFF \
    -DWITH_PLATFORM_SERVER=OFF -DWITH_WAYLAND=OFF -DWITH_MANPAGES=OFF -DBUILD_TESTING=OFF \
    -DWITH_CUPS=OFF -DWITH_PCSC=OFF -DWITH_WEBVIEW=OFF ${FREERDP_CMAKE_ARGS:-} >/dev/null
cmake --build "$src/build" -j"$(nproc)"
cmake --install "$src/build" >/dev/null
"$prefix/bin/xfreerdp" --version | head -1
