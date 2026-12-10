#!/usr/bin/env bash
# Tests a built AppImage without Windows: what can go wrong between "it built" and "it runs here".
#
#   packaging/appimage/smoke-test.sh <AppImage> [screenshot folder]
#
# 1. Contents: VERSION, the license texts, every binary and library finds its libraries on this system (ldd),
#    xfreerdp and the Looking Glass client start, the bundled WinApps is a git checkout whose "git pull" works offline
#    (WinApps' setup.sh stops when it fails) and whose scripts parse.
# 2. The GUI: its first start, then with WinApps set up once per page (Apps, Settings, New Windows VM, and SMOKE_VM's
#    page when set: an existing libvirt VM), in its own Xvfb (never on your screen) with its own HOME: it must still run
#    after 10 s, print no panic, and (with ImageMagick) draw a window, saved as <page>.png in the screenshot folder.
# Needs: Xvfb, git; optional: ImageMagick (import, identify).
set -euo pipefail
app=$(readlink -f "${1:?usage: smoke-test.sh <AppImage> [screenshot folder]}")
shots=${2:-}
[ -z "$shots" ] || { mkdir -p "$shots" && shots=$(readlink -f "$shots"); }
work=$(mktemp -d)
xvfb='' pid=''
cleanup() { for p in $pid $xvfb; do kill "$p" 2>/dev/null && wait "$p" 2>/dev/null; done; rm -rf "$work"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

echo "== contents"
(cd "$work" && "$app" --appimage-extract >/dev/null)  # (no FUSE needed)
root=$work/squashfs-root
share=$root/usr/share/winapps-wrapper
cat "$share/VERSION"
for f in winapps-wrapper.txt looking-glass.txt freerdp.txt rust/LIST.txt rust/Apache-2.0.txt; do
    [ -s "$share/licenses/$f" ] || fail "license text missing: $f"
done
for f in "$root"/usr/bin/* "$share"/bin/* "$share"/lib/*; do
    [ -L "$f" ] && continue
    missing=$(LD_LIBRARY_PATH='' ldd "$f" 2>&1 | grep 'not found' || true)
    [ -z "$missing" ] || fail "${f#"$root"/}: $missing"
done
echo "all libraries found"
grep -q '^This is FreeRDP version' <<< "$("$share/bin/xfreerdp" --version)" || fail "xfreerdp doesn't start"
# (--help exits 255 after logging its version: that line shows it loaded and ran)
grep -q 'Looking Glass (' <<< "$(env -u DISPLAY -u WAYLAND_DISPLAY "$share/bin/looking-glass-client" --help 2>&1 || true)" \
    || fail "the Looking Glass client doesn't start"
echo "xfreerdp and looking-glass-client start"
if [ -d "$share/winapps" ]; then
    git -C "$share/winapps" -c safe.directory='*' pull -q --no-rebase || fail "the bundled WinApps' git pull fails"
    for f in setup.sh bin/winapps; do bash -n "$share/winapps/$f" || fail "WinApps $f doesn't parse"; done
    echo "bundled WinApps: git pull works offline, scripts parse"
fi

echo "== GUI"
export HOME=$work/home
unset WAYLAND_DISPLAY XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR
mkdir -p "$HOME/.local/share/winapps-gui"
Xvfb -displayfd 3 -screen 0 1600x1000x24 -nolisten tcp 3>"$work/display" 2>"$work/xvfb.log" &
xvfb=$!
for _ in $(seq 50); do [ -s "$work/display" ] && break; sleep 0.1; done
[ -s "$work/display" ] || { cat "$work/xvfb.log"; fail "Xvfb didn't start"; }
DISPLAY=:$(cat "$work/display")
export DISPLAY
# first start (no winapps.conf, no WinApps: the New VM page and the offer to install WinApps), then set up: a
# winapps.conf and WinApps installed the way its setup.sh does it (links in ~/.local/bin), each page in turn
pages=(first-start Apps Settings NewVm)
[ -z "${SMOKE_VM:-}" ] || pages+=("Vm(\"$SMOKE_VM\")")
for page in "${pages[@]}"; do
    name=$(sed 's/^Vm(.*/vm/; s/NewVm/newvm/; s/Apps/apps/; s/Settings/settings/' <<< "$page")
    if [ "$page" = Apps ]; then  # (after the first start: AppRun has copied the bundled WinApps by now)
        mkdir -p "$HOME/.config/winapps" "$HOME/.local/bin"
        printf '%s\n' 'RDP_USER="user"' 'RDP_PASS="password"' 'WAFLAVOR="libvirt"' "VM_NAME=\"${SMOKE_VM:-RDPWindows}\"" \
            'export LIBVIRT_DEFAULT_URI="qemu:///system"' > "$HOME/.config/winapps/winapps.conf"
        wa=$HOME/.local/share/winapps-wrapper/winapps
        [ -d "$wa" ] || fail "AppRun didn't copy the bundled WinApps to ~/.local/share/winapps-wrapper"
        ln -s "$wa" "$HOME/.local/bin/winapps-src"
        ln -s "$wa/bin/winapps" "$HOME/.local/bin/winapps"
        ln -s "$wa/setup.sh" "$HOME/.local/bin/winapps-setup"
    fi
    # (the saved state: JSON holding a RON string, hence the escaped quotes)
    [ "$page" = first-start ] || printf '{"app": "(tab:%s)"}' "${page//\"/\\\"}" > "$HOME/.local/share/winapps-gui/app.ron"
    log=$work/gui-$name.log
    "$root/AppRun" >"$log" 2>&1 &
    pid=$!
    sleep 10
    kill -0 "$pid" 2>/dev/null || { cat "$log"; fail "the GUI exited on page $page"; }
    if [ -n "$shots" ] && command -v import >/dev/null; then
        import -window root "$shots/$name.png"
        colours=$(identify -format %k "$shots/$name.png")
        [ "$colours" -gt 100 ] || fail "page $page looks blank ($colours colours)"
    fi
    kill "$pid"; wait "$pid" 2>/dev/null || true; pid=''
    ! grep -n 'panicked' "$log" || fail "the GUI panicked on page $page"
    echo "page $page: runs${shots:+, screenshot $name.png}"
done
echo "== all smoke tests passed"
