#!/usr/bin/env bash
# Builds xfreerdp (the submodule freerdp with patches/freerdp/*.patch) into PREFIX (default ~/.local/opt/freerdp-shareframe).
# The WinApps GUI uses PREFIX/bin/xfreerdp in RDP mode when it exists (via WinApps' FREERDP_COMMAND).
#
#   ./build-freerdp.sh [prefix]          (FREERDP_CMAKE_ARGS: extra cmake options, e.g. the AppImage build's)
#
# Patch: RemoteApp windows get a 5 px grab band inside their edges; the window manager resizes them
# and Windows follows live (stock xfreerdp only offers Windows' 1-2 px border, and sizes after release).
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
prefix=${1:-$HOME/.local/opt/freerdp-shareframe}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/winapps-shareframe
src=$cache/freerdp-src build=$cache/freerdp-build

# The FreeRDP release the patches are made against: the submodule freerdp (fetched on first use; the AppImage build
# fetches it before its container starts). Built from a patched copy without .git, a git repository only while
# patching so "git apply" follows FreeRDP's .gitattributes; FreeRDP's version is written in its CMake files.
[ -e "$here/freerdp/.git" ] || git -C "$here" submodule update --init freerdp
rm -rf "${src:?}" && mkdir -p "$src"
tar -C "$here/freerdp" --exclude=.git -c . | tar -C "$src" -x
git -C "$src" init -q
for p in "$here"/patches/freerdp/0*.patch; do
    git -C "$src" apply "$p"
done
rm -rf "$src/.git"
cmake -S "$src" -B "$build" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DWITH_CLIENT_SDL=OFF -DWITH_SERVER=OFF -DWITH_SAMPLE=OFF -DWITH_PROXY=OFF -DWITH_SHADOW=OFF \
    -DWITH_PLATFORM_SERVER=OFF -DWITH_WAYLAND=OFF -DWITH_MANPAGES=OFF -DBUILD_TESTING=OFF \
    -DWITH_CUPS=OFF -DWITH_PCSC=OFF -DWITH_WEBVIEW=OFF ${FREERDP_CMAKE_ARGS:-} >/dev/null
cmake --build "$build" -j"$(nproc)"
cmake --install "$build" >/dev/null
"$prefix/bin/xfreerdp" --version | head -1
