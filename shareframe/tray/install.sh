#!/usr/bin/env bash
# Installs the WinApps tray bridge: Windows' tray icons in the Linux tray, for Looking Glass and RDP alike.
#
#   tray/install.sh            build (if needed), install in the VM and on Linux, start both
#   tray/install.sh --remove   undo all of it
#
# Needs the VM running with the QEMU guest agent (setup-vm.sh installs it), and x86_64-w64-mingw32-gcc to build.
# Windows: C:\ProgramData\WinApps\tray (traybridge.exe, trayhook.dll, token.txt readable by the user only), a firewall
# rule for TCP $TRAY_PORT from the local subnet, and the logon task "WinAppsTray".
# Linux: ~/.config/winapps/tray.token and ~/.config/autostart/winapps-tray.desktop (runs tray/winapps-tray).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=/dev/null
source "$HOME/.config/winapps/winapps.conf"
vm=${VM_NAME:-RDPWindows}
user=${RDP_USER:?RDP_USER is not set in winapps.conf}
port=${TRAY_PORT:-47800}
dir='C:\ProgramData\WinApps\tray'
token_file=$HOME/.config/winapps/tray.token
autostart=$HOME/.config/autostart/winapps-tray.desktop

ga() { virsh -c qemu:///system qemu-agent-command "$vm" "$1"; }

# Runs PowerShell "$1" in the VM (as SYSTEM) and prints its output.
gps() {
    local pid r
    pid=$(ga "$(jq -nc --arg c "$1" '{execute:"guest-exec",arguments:{path:"powershell.exe",
        arg:["-NoProfile","-NonInteractive","-Command",$c],"capture-output":true}}')" | jq .return.pid)
    for _ in $(seq 120); do
        r=$(ga "{\"execute\":\"guest-exec-status\",\"arguments\":{\"pid\":$pid}}")
        [ "$(jq .return.exited <<<"$r")" = true ] && break
        sleep 0.5
    done
    jq -r '.return | (."out-data" // "" | @base64d), (."err-data" // "" | @base64d)' <<<"$r"
}

# Copies the local file "$1" to the Windows path "$2".
gput() {
    local h chunk tmp
    h=$(ga "$(jq -nc --arg p "$2" '{execute:"guest-file-open",arguments:{path:$p,mode:"wb"}}')" | jq .return)
    tmp=$(mktemp -d)
    split -b 49152 "$1" "$tmp/c."
    for chunk in "$tmp"/c.*; do
        ga "$(jq -nc --argjson h "$h" --arg b "$(base64 -w0 "$chunk")" \
            '{execute:"guest-file-write",arguments:{handle:$h,"buf-b64":$b}}')" >/dev/null
    done
    ga "{\"execute\":\"guest-file-close\",\"arguments\":{\"handle\":$h}}" >/dev/null
    rm -rf "$tmp"
}

stop_windows() {
    gps "schtasks /end /tn WinAppsTray 2>\$null | Out-Null; Stop-Process -Name traybridge -Force -EA 0; Start-Sleep 1" \
        >/dev/null
}

if [ "${1:-}" = --remove ]; then
    pkill -f "$here/winapps-tray" || true
    rm -f "$autostart" "$token_file"
    stop_windows
    gps "schtasks /delete /tn WinAppsTray /f 2>\$null | Out-Null
        Remove-NetFirewallRule -DisplayName 'WinApps tray bridge' -EA 0
        Remove-Item -Recurse -Force '$dir' -EA 0; 'removed'"
    exit 0
fi

echo "1/3 Build"
make -s -C "$here/guest"

echo "2/3 Windows"
[ -s "$token_file" ] || (umask 077 && head -c 32 /dev/urandom | base64 -w0 | tr '+/' '-_' | tr -d = >"$token_file")
stop_windows
# Explorer keeps a hook DLL loaded for a while after the unhook; a loaded DLL can still be renamed.
gps "New-Item -ItemType Directory -Force '$dir' | Out-Null
    Remove-Item '$dir\\*.old' -Force -EA 0
    if (Test-Path '$dir\\trayhook.dll') { Rename-Item '$dir\\trayhook.dll' \"trayhook.\$(Get-Random).old\" }" >/dev/null
gput "$here/guest/traybridge.exe" "$dir\\traybridge.exe"
gput "$here/guest/trayhook.dll" "$dir\\trayhook.dll"
gput "$token_file" "$dir\\token.txt"
gps "\$ErrorActionPreference = 'Stop'
    icacls '$dir\\token.txt' /inheritance:r /grant:r '${user}:R' 'SYSTEM:F' 'Administrators:F' | Out-Null
    Remove-NetFirewallRule -DisplayName 'WinApps tray bridge' -EA 0
    New-NetFirewallRule -DisplayName 'WinApps tray bridge' -Direction Inbound -Action Allow -Protocol TCP \`
        -LocalPort $port -RemoteAddress LocalSubnet -Program '$dir\\traybridge.exe' | Out-Null
    schtasks /create /tn WinAppsTray /tr '\"$dir\\traybridge.exe\" $port' /sc onlogon /it /ru '$user' /f | Out-Null
    schtasks /run /tn WinAppsTray | Out-Null
    Start-Sleep 2
    if (Get-Process traybridge -EA 0) { 'traybridge running' } else { 'traybridge NOT running' }"

echo "3/3 Linux"
mkdir -p "$(dirname "$autostart")"
cat >"$autostart" <<EOF
[Desktop Entry]
Type=Application
Name=WinApps tray
Comment=Windows tray icons in the Linux tray
Exec=$here/winapps-tray
NoDisplay=true
X-KDE-autostart-phase=2
EOF
pkill -f "$here/winapps-tray" || true
setsid -f "$here/winapps-tray" &>>"${XDG_STATE_HOME:-$HOME/.local/state}/winapps-tray.log"
echo "Started; log: ${XDG_STATE_HOME:-$HOME/.local/state}/winapps-tray.log"
