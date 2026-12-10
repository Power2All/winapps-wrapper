# shellcheck shell=bash
# Looking Glass viewer for WinApps. lg-freerdp (WinApps' FREERDP_COMMAND in winapps.conf) sources this and calls
# waLookingGlass with the arguments WinApps gives FreeRDP.
#
# Apps start in Windows' console session, the one Looking Glass shows (RDP sessions are invisible to it), through the
# QEMU guest agent and a scheduled task that runs a launch file as the signed-in user (made by guest/provision.bat).
#
# Two modes:
# - Desktop (default): every app opens on the Windows desktop, shown in one Looking Glass window.
# - Per app (LG_PER_APP=1): every app gets its own IDD monitor (1 .. LG_MONITORS-1) and its own borderless Looking
#   Glass window titled with the app's name. guest/launch-app.ps1 keeps the app filling that monitor; the monitor
#   follows the Linux window's size (win:setGuestRes). When the app exits its window closes; when the window is closed
#   the app is moved back to the desktop (never killed). Needs the IDD with Monitors >= 2 and per-monitor input.
#
# winapps.conf settings (all optional except FREERDP_COMMAND):
#   LG_CLIENT        the client binary        (default: the WinApps Wrapper AppImage's, ../bin next to this script;
#                                             else ~/Coding/LookingGlass-B8rc1/client/build/looking-glass-client)
#   LG_SHM           the shared memory file   (default: /dev/kvmfr<n> when the running VM uses the kvmfr module,
#                    see kvmfr.sh, else /dev/shm/looking-glass; monitor n > 0 uses <LG_SHM>-n)
#   LG_PER_APP       1 = one window per app (default 0)
#   LG_MONITORS      IDD monitors incl. the desktop one (default 1; per-app mode needs >= 2; must match the IDD's
#                    Monitors setting and the VM's IVSHMEM devices, see setup-vm.sh)
#   LG_SPICE         1 = also connect SPICE (default 0). The IDD carries keyboard, mouse and clipboard over LGMP;
#                    only the legacy DXGI host needs SPICE for input. With SPICE on, gnif-next's client quits when
#                    the VM restarts (SPICE loss = shutdown); without it the client waits for the VM to return.
#   LG_SPICE_PORT    the VM's SPICE port when LG_SPICE=1 (default: 5910, see setup-vm.sh)
#   LG_ARGS          extra client options, e.g. "input:escapeKey=KEY_RIGHTCTRL"
#   LG_CROP          per-app windows: 1 (default) = crop: the app keeps its own size on a fixed-size monitor
#                    (your largest screen) and the window shows just the app; resizing the window resizes the app
#                    (live, no resolution change). 0 = the monitor follows the window's size (the app fills it).

lgHere=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
if [ -z "${LG_CLIENT:-}" ]; then
    LG_CLIENT=$lgHere/../bin/looking-glass-client
    [ -x "$LG_CLIENT" ] || LG_CLIENT=$HOME/Coding/LookingGlass-B8rc1/client/build/looking-glass-client
fi
# The AppImage's client brings its own libdecor but no frame plugins: use the host's (none: no frames, still works).
if [ -z "${LIBDECOR_PLUGIN_DIR:-}" ] && [ -e "$(dirname "$LG_CLIENT")/../lib/libdecor-0.so.0" ]; then
    for d in /usr/lib/x86_64-linux-gnu /usr/lib64 /usr/lib; do
        [ -d "$d/libdecor/plugins-1" ] && { export LIBDECOR_PLUGIN_DIR=$d/libdecor/plugins-1; break; }
    done
fi
LG_SHM="${LG_SHM:-}"
LG_PER_APP="${LG_PER_APP:-0}"
LG_MONITORS="${LG_MONITORS:-1}"
LG_SPICE="${LG_SPICE:-0}"
LG_SPICE_PORT="${LG_SPICE_PORT:-5910}"
LG_ARGS="${LG_ARGS:-}"
LG_CROP="${LG_CROP:-1}"
LG_LOG="${APPDATA_PATH:-/tmp}/looking-glass-client.log"

# The shared memory of monitor "$1".
lgShm() {
    if [ -z "$LG_SHM" ] && virsh dumpxml "$VM_NAME" 2>/dev/null | grep -q "mem-path=/dev/kvmfr$1,"; then
        echo "/dev/kvmfr$1"
    elif [ "$1" = 0 ]; then
        echo "${LG_SHM:-/dev/shm/looking-glass}"
    else
        echo "${LG_SHM:-/dev/shm/looking-glass}-$1"
    fi
}

# One QEMU guest agent command (JSON) -> its "return" value.
lgAgent() {
    local out
    out=$(virsh qemu-agent-command "$VM_NAME" "$1" 2>/dev/null) || return 1
    jq -c '.return' <<<"$out"
}

# Writes "$2" (raw bytes) to the Windows file "$1".
lgWriteGuest() {
    local handle
    handle=$(lgAgent "$(jq -nc --arg p "$1" '{execute:"guest-file-open",arguments:{path:$p,mode:"w"}}')") || return 1
    lgAgent "$(jq -nc --argjson h "$handle" --arg b "$(printf '%s' "$2" | base64 -w0)" \
        '{execute:"guest-file-write",arguments:{handle:$h,"buf-b64":$b}}')" >/dev/null
    lgAgent "$(jq -nc --argjson h "$handle" '{execute:"guest-file-close",arguments:{handle:$h}}')" >/dev/null
}

# Prints the Windows file "$1" (empty if missing).
lgReadGuest() {
    local handle data
    handle=$(lgAgent "$(jq -nc --arg p "$1" '{execute:"guest-file-open",arguments:{path:$p,mode:"r"}}')")
    [[ $handle =~ ^[0-9]+$ ]] || return 0
    data=$(lgAgent "$(jq -nc --argjson h "$handle" '{execute:"guest-file-read",arguments:{handle:$h,count:4096}}')")
    lgAgent "$(jq -nc --argjson h "$handle" '{execute:"guest-file-close",arguments:{handle:$h}}')" >/dev/null
    jq -r '."buf-b64" // "" | @base64d' <<<"$data"
}

lgRunTask() {
    lgAgent "$(jq -nc --arg t "$1" \
        '{execute:"guest-exec",arguments:{path:"C:\\Windows\\System32\\schtasks.exe",arg:["/run","/tn",$t]}}')" >/dev/null
}

# The Windows program "$1"'s icon, as a file for the client's win:icon (square premultiplied ARGB8888, cached per
# program); prints nothing when there is none. The first time ~1-2 s (PowerShell in the VM).
lgAppIcon() {
    local f pid r i ps
    f="${XDG_CACHE_HOME:-$HOME/.cache}/winapps-shareframe/icons/$(printf '%s' "${1,,}" | md5sum | cut -c1-16).argb"
    [ -s "$f" ] && { echo "$f"; return; }
    ps="\$e = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$(printf '%s' "$1" | base64 -w0)'))
        if (-not (Test-Path -LiteralPath \$e)) {
            \$c = Get-Command \$e -CommandType Application -EA 0 | Select-Object -First 1
            \$k = Get-ItemProperty \"HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\\$e\" -EA 0
            \$e = if (\$c) { \$c.Source } elseif (\$k) { \$k.'(default)'.Trim('\"') } else { exit 1 }
        }
        Add-Type -AssemblyName System.Drawing
        Add-Type -Namespace W -Name I -MemberDefinition '[DllImport(\"shell32.dll\", CharSet = CharSet.Unicode)]
            public static extern int SHDefExtractIcon(string f, int i, uint fl, out IntPtr big, IntPtr small, uint size);'
        \$h = [IntPtr]::Zero
        if ([W.I]::SHDefExtractIcon(\$e, 0, 0, [ref]\$h, [IntPtr]::Zero, 128) -ne 0) { exit 1 }
        \$b = [Drawing.Icon]::FromHandle(\$h).ToBitmap()
        \$d = \$b.LockBits([Drawing.Rectangle]::new(0, 0, \$b.Width, \$b.Height), 'ReadOnly', 'Format32bppPArgb')
        \$a = New-Object byte[] (\$d.Stride * \$b.Height)
        [Runtime.InteropServices.Marshal]::Copy(\$d.Scan0, \$a, 0, \$a.Length)
        [Convert]::ToBase64String(\$a)"
    pid=$(lgAgent "$(jq -nc --arg c "$ps" '{execute:"guest-exec",arguments:{path:"powershell.exe",
        arg:["-NoProfile","-NonInteractive","-Command",$c],"capture-output":true}}')" | jq -r .pid) || return 0
    [[ $pid =~ ^[0-9]+$ ]] || return 0
    for ((i = 0; i < 40; i++)); do
        r=$(lgAgent "{\"execute\":\"guest-exec-status\",\"arguments\":{\"pid\":$pid}}") || return 0
        [ "$(jq .exited <<<"$r")" = true ] && break
        sleep 0.2
    done
    [ "$(jq .exitcode <<<"$r")" = 0 ] || return 0
    mkdir -p "${f%/*}"
    jq -r '."out-data" // ""' <<<"$r" | base64 -d | tr -d '\r\n' | base64 -d >"$f.tmp" 2>/dev/null &&
        [ -s "$f.tmp" ] && mv "$f.tmp" "$f" && echo "$f"
    rm -f "$f.tmp"
}

lgSpiceArgs() {
    if [ "$LG_SPICE" = 1 ]; then
        echo "spice:host=127.0.0.1 spice:port=$LG_SPICE_PORT"
    else
        echo "spice:enable=no"
    fi
}

# ---- desktop mode ----

# Starts "$1" (a Windows program) with arguments "$2" on the Windows desktop.
# ponytail: one launch.cmd for all desktop-mode launches; two within ~1 s can overwrite each other.
lgLaunch() {
    lgWriteGuest 'C:\ProgramData\WinApps\launch.cmd' "$(printf 'chcp 65001 >nul\r\nstart "" "%s" %s\r\n' "$1" "$2")"
    lgRunTask WinAppsLaunch
}

lgShow() {
    # The client renames its process title to "Looking Glass Client <version>: <guest>"; the desktop client is the
    # one without a per-app pid file.
    local p
    for p in $(pgrep -u "$USER" -f "^($LG_CLIENT|Looking Glass Client )"); do
        grep -qsx "$p" "${APPDATA_PATH:-/tmp}"/lg-slot-*.pid || return 0
    done
    # shellcheck disable=SC2046,SC2086 # word splitting intended
    setsid -f "$LG_CLIENT" -f "$(lgShm 0)" $(lgSpiceArgs) win:title="Windows (Looking Glass)" $LG_ARGS &>"$LG_LOG"
}

# ---- per-app mode ----

lgSlotPid() { echo "${APPDATA_PATH:-/tmp}/lg-slot-$1.pid"; }

# Prints the first app monitor without a live client.
lgFreeSlot() {
    local k pid
    for ((k = 1; k < LG_MONITORS; k++)); do
        pid=$(cat "$(lgSlotPid "$k")" 2>/dev/null)
        [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && continue
        echo "$k"
        return 0
    done
    return 1
}

# Follows one app monitor: app gone -> close its window; window closed -> move the app back to the desktop.
lgWatch() {
    local k=$1 pid=$2 state
    while sleep 1; do
        if ! kill -0 "$pid" 2>/dev/null; then
            lgWriteGuest "C:\\ProgramData\\WinApps\\slot-$k.recall" "1"
            break
        fi
        state=$(lgReadGuest "C:\\ProgramData\\WinApps\\slot-$k.state")
        if [[ $state == exited* || $state == recalled* ]]; then
            kill "$pid" 2>/dev/null
            break
        fi
    done
    rm -f "$(lgSlotPid "$k")"
}

# The largest Linux screen, WIDTHxHEIGHT in pixels (KDE's kscreen-doctor; else LG_CROP_MAX), at most LG_CROP_MAX: the
# size of app monitors in crop mode, the largest an app window can get.
# ponytail: LG_CROP_MAX defaults to 5K (5120x2880, ~59 MB a frame) so a few frames fit the 256 MB IVSHMEM; raise both
# for an 8K screen. Needs ShareFrame 58207+: older builds break Windows' compositor on monitors over 64 MB of backing.
lgLargestScreen() {
    local max=${LG_CROP_MAX:-5120x2880}
    kscreen-doctor -j 2>/dev/null | jq -r --argjson mw "${max%x*}" --argjson mh "${max#*x}" '
        [.outputs[] | select(.enabled) | .currentModeId as $m | .modes[] | select(.id == $m) | .size] |
        if length > 0 then "\([map(.width) | max, $mw] | min)x\([map(.height) | max, $mh] | min)" else empty end' \
        2>/dev/null | grep -x '[0-9]*x[0-9]*' || echo "$max"
}

# Starts "$2" with arguments "$3" on app monitor "$1" in a borderless window titled "$4", app id "$5" (WinApps' window
# class: its .desktop file's StartupWMClass, so the Linux taskbar shows the app's own icon and groups it).
lgLaunchApp() {
    local k=$1 prog=$2 cmd=$3 name=$4 appId=$5 shm pid icon crop=() cropArg=""
    shm=$(lgShm "$k")
    if [ "$LG_CROP" = 1 ]; then
        crop=(win:cropToWindow=yes "win:cropMonitor=$(lgLargestScreen)")
        cropArg=" -Crop"
    fi
    lgWriteGuest "C:\\ProgramData\\WinApps\\slot-$k.state" "starting"
    lgWriteGuest "C:\\ProgramData\\WinApps\\launch-$k.cmd" "$(printf \
        'powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File C:\\ProgramData\\WinApps\\launch-app.ps1 -Slot %s -Exe "%s" -ArgsB64 "%s"%s\r\n' \
        "$k" "$prog" "$(printf '%s' "$cmd" | base64 -w0)" "$cropArg")"
    lgRunTask "WinAppsLaunch$k"
    # The app's own icon in the taskbar (apps without a WinApps .desktop file have no other; with one, the same).
    icon=$(lgAppIcon "$prog")

    # shellcheck disable=SC2046,SC2086 # word splitting intended
    setsid "$LG_CLIENT" -f "$shm" spice:enable=no win:borderless=yes win:title="$name" \
        ${appId:+"win:appId=$appId"} ${icon:+"win:icon=$icon"} "${crop[@]}" \
        $LG_ARGS \
        &>"${LG_LOG%.log}-$k.log" &
    pid=$!
    echo "$pid" >"$(lgSlotPid "$k")"
    lgWatch "$k" "$pid" </dev/null &>>"${LG_LOG%.log}-$k.log" &
    disown
}

# Called like FreeRDP. Only /app:program:<exe>[,...][,name:<name>][,cmd:<args>] is used; without /app (the full
# desktop) the desktop client is just shown.
waLookingGlass() {
    local arg app="" prog="" cmd="" name="" class="" slot
    for arg in "$@"; do
        [[ $arg == /app:* ]] && app=${arg#/app:}
        [[ $arg == /wm-class:* ]] && class=${arg#/wm-class:}
    done
    if [ -z "$app" ]; then
        lgShow
        return
    fi

    prog=${app#program:}
    prog=${prog%%,*}
    [[ $app == *,cmd:* ]] && cmd=${app#*,cmd:}
    if [[ $app == *,name:* ]]; then
        name=${app#*,name:}
        name=${name%%,cmd:*}
    fi
    if [[ $cmd == *'\\tsclient\'* ]]; then
        # ponytail: no shared folder without RDP yet; needs virtiofs (or SMB) and a path mapping here.
        notify-send --app-name="WinApps" "Looking Glass" "Opening Linux files isn't supported in Looking Glass mode yet; starting the app without it."
        cmd=""
    fi

    if [ "$LG_PER_APP" = 1 ] && slot=$(lgFreeSlot); then
        lgLaunchApp "$slot" "$prog" "$cmd" "${name:-$(basename "${prog//\\//}")}" "$class"
        return
    fi
    [ "$LG_PER_APP" = 1 ] &&
        notify-send --app-name="WinApps" "Looking Glass" "All app monitors are in use; opening on the Windows desktop."
    lgLaunch "$prog" "$cmd"
    lgShow
}
