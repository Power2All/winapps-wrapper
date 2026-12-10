#!/usr/bin/env bash
# One-time setup of the WinApps VM for Looking Glass mode (FREERDP_COMMAND=".../lg-freerdp"). Run it with the VM running and
# not otherwise in use; it ends with the VM restarted. Safe to run again.
#
#   ./setup-vm.sh
#
# Host: downloads Windows' pieces (once, to ~/.cache/winapps-shareframe/dl), creates /dev/shm/looking-glass, and adds
# to the VM: a 256 MB IVSHMEM device (Looking Glass), a QEMU guest agent channel, and SPICE fixed at
# 127.0.0.1:$LG_SPICE_PORT (the client's keyboard and mouse).
# Windows: guest/provision.bat over RDP (drivers, guest agent, Looking Glass host, launch task, automatic sign-in).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=/dev/null
source "$HOME/.config/winapps/winapps.conf"
vm=${VM_NAME:-RDPWindows}
uri=${LIBVIRT_DEFAULT_URI:-qemu:///system}
port=${LG_SPICE_PORT:-5910}
dl=$HOME/.cache/winapps-shareframe/dl
guest=$HOME/.cache/winapps-shareframe/guest
lg=B8-rc1   # must match the client: ~/Coding/LookingGlass is checked out at this tag
virtio=0.1.302
v() { virsh -c "$uri" "$@"; }

echo "1/4 Windows' files"
mkdir -p "$dl"
get() { [ -s "$dl/$1" ] || curl -fL --progress-bar -o "$dl/$1" "$2"; }
get "looking-glass-host-$lg.zip" "https://looking-glass.io/artifact/$lg/host"
get "virtio-win-$virtio.iso" "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-$virtio-1/virtio-win-$virtio.iso"
get virtio-win10-prewhql-0.1-161.zip https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/upstream-virtio/virtio-win10-prewhql-0.1-161.zip
rm -rf "$guest" && mkdir -p "$guest"
7z e -y -o"$guest/ivshmem" "$dl/virtio-win10-prewhql-0.1-161.zip" 'Win10/amd64/ivshmem.*' >/dev/null
7z e -y -o"$guest/vioserial" "$dl/virtio-win-$virtio.iso" 'vioserial/w11/amd64/vioser.*' >/dev/null
7z e -y -o"$guest" "$dl/virtio-win-$virtio.iso" guest-agent/qemu-ga-x86_64.msi >/dev/null
7z e -y -o"$guest" "$dl/looking-glass-host-$lg.zip" looking-glass-host-setup.exe >/dev/null
cp "$here/guest/provision.bat" "$here/guest/launch-app.ps1" "$guest/"

echo "2/4 Shared memory file"
# QEMU (libvirt-qemu, in group kvm) and you both read and write it. /dev/shm is emptied at boot: see the README for
# the tmpfiles.d line that recreates it.
# One per Looking Glass monitor (LG_MONITORS in winapps.conf, default 1): looking-glass, looking-glass-1, ...
shms=(looking-glass)
for ((i = 1; i < ${LG_MONITORS:-1}; i++)); do shms+=("looking-glass-$i"); done
for s in "${shms[@]}"; do
    [ -e "/dev/shm/$s" ] || install -m 0660 -g kvm /dev/null "/dev/shm/$s"
    # QEMU sizes an empty file but refuses an existing smaller one ("backing store size ... is too small").
    # 256 MiB: the IDD needs that much frame capacity for large guest resolutions (e.g. 5120x2065).
    [ "$(stat -c %s "/dev/shm/$s")" -eq 0 ] || [ "$(stat -c %s "/dev/shm/$s")" -ge 268435456 ] ||
        truncate -s 256M "/dev/shm/$s"
done

echo "3/4 VM devices (apply at the restart below)"
xml=$(v dumpxml --inactive "$vm")
for s in "${shms[@]}"; do
    grep -q "<shmem name='$s'" <<<"$xml" ||
        virt-xml -c "$uri" "$vm" --add-device --shmem name="$s",model.type=ivshmem-plain,size=256,size.unit=M >/dev/null
done
grep -q "org.qemu.guest_agent.0" <<<"$xml" ||
    virt-xml -c "$uri" "$vm" --add-device --channel unix,target.type=virtio,target.name=org.qemu.guest_agent.0 >/dev/null
grep -q "<graphics type='spice' port='$port'" <<<"$xml" ||
    virt-xml -c "$uri" "$vm" --edit type=spice --graphics spice,port="$port",listen=127.0.0.1 >/dev/null

echo "4/4 Windows setup (over RDP), then a restart"
mac=$(v domiflist "$vm" | grep -oE '([0-9a-f]{2}:){5}[0-9a-f]{2}' | head -1)
ip=${RDP_IP:-$(v net-dhcp-leases default | grep -F "$mac" | grep -oE '([0-9]{1,3}\.){3}[0-9]{1,3}' | head -1)}
[ -n "$ip" ] || { echo "the VM has no address: is it running?" >&2; exit 1; }
rdp=$(command -v xfreerdp3 || command -v xfreerdp || command -v sdl-freerdp3)
rm -f "$guest/provision.done"
timeout 600 "$rdp" /d:"${RDP_DOMAIN:-}" /u:"$RDP_USER" /p:"$RDP_PASS" /v:"$ip":"${RDP_PORT:-3389}" /cert:tofu +home-drive \
    -wallpaper "/app:program:C:\\Windows\\System32\\cmd.exe,cmd:/C \\\\tsclient\\home\\.cache\\winapps-shareframe\\guest\\provision.bat $RDP_PASS" \
    &>"$guest/rdp.log" || true
[ -e "$guest/provision.done" ] || { echo "provision.bat didn't finish (FreeRDP log: $guest/rdp.log)" >&2; exit 1; }
# provision.bat shuts Windows down
for _ in $(seq 60); do grep -q "shut off" <<< "$(v domstate "$vm")" && break; sleep 3; done
grep -q "shut off" <<< "$(v domstate "$vm")" || { echo "the VM didn't shut down; shut it down and start it yourself" >&2; exit 1; }
v start "$vm" >/dev/null
echo "Done. Set FREERDP_COMMAND=\"$here/lg-freerdp\" in winapps.conf (or pick Looking Glass in the WinApps GUI), then e.g. 'winapps windows'."
