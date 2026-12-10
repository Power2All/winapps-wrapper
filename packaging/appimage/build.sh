#!/usr/bin/env bash
# Builds dist/WinApps_Wrapper-x86_64.AppImage in an Ubuntu 22.04 container (podman or docker).
#
#   packaging/appimage/build.sh [--vgpu <ShareFrame release .zip> | --no-vgpu] [--lg-idd <driver build folder>]
#                               [--winapps <commit> | --no-winapps]
#
# The AppImage holds the GUI, the patched Looking Glass client (the submodule shareframe/looking-glass with
# shareframe/patches/looking-glass) and xfreerdp (the submodule shareframe/freerdp with patches/freerdp), the
# add-on's scripts and the ShareFrame vGPU driver release (default:
# the newest ZIP in ~/Coding/vGPU_Driver/tools/standalone-installer/dist) and the Looking Glass Windows driver
# (default: the newest ~/shareframe-gpu-spike/lg-build/results-patched*/build), and WinApps, unmodified, at one commit
# (default: the one in packaging/appimage/WINAPPS, the commit tested with the rest), as a git checkout without
# docs/ (screenshots) that "git pull" leaves as it is, offline: the GUI installs it with WinApps' own setup.sh.
# SHAREFRAME: the winapps-shareframe add-on (default: shareframe/ in this repo). WINAPPS_SRC: a WinApps git checkout
# (default: ~/Coding/winapps; else a clone of winapps-org/winapps in the cache). OUT: where the AppImage goes.
# ENGINE: podman or docker (default: podman if installed).
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
wrapper=$(readlink -f "$here/../..")
shareframe=$(readlink -f "${SHAREFRAME:-$wrapper/shareframe}")
out=${OUT:-$wrapper/dist}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/winapps-wrapper-appimage
engine=${ENGINE:-$(command -v podman || command -v docker)} || { echo "needs podman or docker" >&2; exit 1; }

zip=$(ls -t "$HOME"/Coding/vGPU_Driver/tools/standalone-installer/dist/*.zip 2>/dev/null | head -1 || true)  # newest by date: the build stamp in the name does not rise
# the Looking Glass Windows driver: the driver build tree's newest results-patched*/build (by date)
idd=$(ls -td "$HOME"/shareframe-gpu-spike/lg-build/results-patched*/build 2>/dev/null | head -1 || true)
waref=$(cat "$here/WINAPPS")
# Looking Glass and FreeRDP: the submodules shareframe/looking-glass and shareframe/freerdp, fetched on first use
# (one that is there is used as it is)
for m in looking-glass freerdp; do
    [ -e "$shareframe/$m/.git" ] || git -C "$shareframe" submodule update --init --recursive "$m"
done
# Its release tag. A shallow clone without tags (GitHub's checkout) asks the remote which tag is at the pinned commit.
subver() {
    git -C "$1" describe --tags 2>/dev/null && return
    git -C "$1" ls-remote --tags origin 2>/dev/null |
        awk -v h="$(git -C "$1" rev-parse HEAD)" '$1 == h && !t { t = $2; sub("refs/tags/", "", t); sub(/\^\{\}$/, "", t) } END { if (t) print t; else exit 1 }' ||
        git -C "$1" rev-parse --short HEAD
}
lgver=$(subver "$shareframe/looking-glass")
frdpver=$(subver "$shareframe/freerdp")
while [ $# -gt 0 ]; do
    case $1 in
        --vgpu) zip=${2:?--vgpu <release .zip>}; shift ;;
        --no-vgpu) zip= ;;
        --lg-idd) idd=${2:?--lg-idd <folder with LGIdd.dll ...>}; shift ;;
        --winapps) waref=${2:?--winapps <commit>}; shift ;;
        --no-winapps) waref=none ;;
        *) sed -n '2,14p' "$0" >&2; exit 2 ;;
    esac
    shift
done

mkdir -p "$cache" "$out"
rm -rf "$cache/vgpu" && mkdir -p "$cache/vgpu"
if [ -n "$zip" ]; then
    echo "vGPU driver: $zip"
    # (the Windows 7 updates and the setup CD stay out: the GUI copies only the setup into Windows)
    unzip -q "$zip" -x 'Windows 7 updates/*' '*.iso' -d "$cache/vgpu"
fi

rm -rf "$cache/lg-idd" && mkdir -p "$cache/lg-idd"
if [ -n "$idd" ]; then
    echo "Looking Glass driver: $idd"
    for f in LGIdd.dll LGIdd.inf lgidd.cat LGInput.dll LGInput.inf LGInput.cat LGIddHelper.exe LGIddInstall.exe; do
        install -m 644 "$idd/$f" "$cache/lg-idd/"  # (Windows files: no Linux execute bits)
    done
fi

rm -rf "$cache/winapps" && mkdir -p "$cache/winapps"
if [ "$waref" != none ]; then
    wasrc=${WINAPPS_SRC:-$HOME/Coding/winapps}
    if ! git -C "$wasrc" rev-parse -q --verify HEAD >/dev/null 2>&1; then
        wasrc=$cache/winapps-upstream
        [ -d "$wasrc/.git" ] || git clone -q https://github.com/winapps-org/winapps.git "$wasrc"
        git -C "$wasrc" fetch -q origin
    fi
    rev=$(git -C "$wasrc" rev-parse --short "$waref^{commit}")
    echo "WinApps: $rev ($wasrc)"
    # (read only: git archive doesn't touch the checkout; of docs/ only the icon bin/winapps uses)
    git -C "$wasrc" archive "$rev" -- . ':!docs' docs/readme/winapps.svg | tar -x -C "$cache/winapps"
    # setup.sh runs "git pull" in its source folder and stops if that fails: a repository whose origin is itself
    (cd "$cache/winapps" && git init -q -b main && git add -A \
        && git -c user.name=winapps-wrapper -c user.email=winapps-wrapper@localhost -c commit.gpgsign=false \
               commit -qm "WinApps $rev (github.com/winapps-org/winapps), unmodified, without docs/" \
        && git remote add origin . && git fetch -q origin && git branch -q -u origin/main \
        && echo "$rev" > .git/winapps-upstream)
fi

"$engine" build -q -t winapps-wrapper-appimage "$here" >/dev/null
"$engine" run --rm --user "$(id -u):$(id -g)" -e LGVER="$lgver" -e FREERDP_VERSION="$frdpver" \
    -v "$wrapper:/src/wrapper:ro" -v "$shareframe:/src/shareframe:ro" -v "$here:/pkg:ro" \
    -v "$cache/vgpu:/vgpu:ro" -v "$cache/lg-idd:/lg-idd:ro" -v "$cache/winapps:/winapps:ro" -v "$cache:/cache" -v "$out:/out" \
    winapps-wrapper-appimage bash /pkg/inside.sh
echo "Built $out/WinApps_Wrapper-x86_64.AppImage"
