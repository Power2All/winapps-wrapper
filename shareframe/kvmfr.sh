#!/usr/bin/env bash
# Optional: Looking Glass over the kvmfr kernel module instead of /dev/shm files. Same frames, less work per frame:
# the client imports kvmfr memory straight into the GPU (DMA-BUF) instead of copying each frame first. Worth it for
# games and high resolutions; nothing else changes.
#
#   ./kvmfr.sh           turn it on    (needs sudo; run setup-vm.sh first)
#   ./kvmfr.sh --remove  turn it off   (back to /dev/shm/looking-glass*)
#
# Either way the VM switches at its next start; lookingglass.sh follows whatever the running VM uses.
# Host: DKMS module kvmfr (from LG_SRC/module, the AppImage's module/ next to this script, or
# ~/Coding/LookingGlass-B8rc1: must match the client), one /dev/kvmfrN per
# IVSHMEM device of the VM (same sizes), a udev rule (you and group kvm), the devices in libvirt's cgroup_device_acl.
# VM: each <shmem name='looking-glass[-N]'> becomes QEMU arguments on /dev/kvmfrN at the same PCI address, so
# Windows sees the very same devices.
set -euo pipefail

# shellcheck source=/dev/null
source "$HOME/.config/winapps/winapps.conf"
vm=${VM_NAME:-RDPWindows}
uri=${LIBVIRT_DEFAULT_URI:-qemu:///system}
here=$(dirname "$(readlink -f "$0")")
src=${LG_SRC:+$LG_SRC/module}
[ -n "$src" ] || { [ -d "$here/module" ] && src=$here/module || src=$HOME/Coding/LookingGlass-B8rc1/module; }
ver=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$src/dkms.conf")
qemu_conf=/etc/libvirt/qemu.conf
v() { virsh -c "$uri" "$@"; }

# Rewrites the VM's persistent XML (stdin -> stdout): "on" turns the looking-glass shmem devices into kvmfr QEMU
# arguments, "off" turns them back. Prints the device sizes in MiB (comma separated) to fd 3.
convert() {
    python3 -c '
import json, re, sys, xml.etree.ElementTree as ET
Q = "http://libvirt.org/schemas/domain/qemu/1.0"
ET.register_namespace("qemu", Q)
ET.register_namespace("libosinfo", "http://libosinfo.org/xmlns/libvirt/domain/1.0")
mode = sys.argv[1]
dom = ET.fromstring(sys.stdin.read())
devs = dom.find("devices")
cmd = dom.find(f"{{{Q}}}commandline")
if cmd is None:
    cmd = ET.SubElement(dom, f"{{{Q}}}commandline")
args = cmd.findall(f"{{{Q}}}arg")
ours = [a.get("value") for a in args if re.search(r"\blg(mem|dev)\d", a.get("value"))]
sizes = {}
if mode == "on":
    for s in devs.findall("shmem"):
        m = re.fullmatch(r"looking-glass(?:-(\d+))?", s.get("name"))
        if not m:
            continue
        n, size = int(m[1] or 0), s.find("size")
        mib = int(size.text) * {"M": 1, "G": 1024}[size.get("unit", "M")[0]]
        a = s.find("address")
        bus, slot = int(a.get("bus"), 16), int(a.get("slot"), 16)
        devs.remove(s)
        sizes[n] = mib
        for x in ("-object", f"memory-backend-file,id=lgmem{n},mem-path=/dev/kvmfr{n},size={mib}M,share=on",
                  # JSON, as libvirt writes its own -device: QEMU creates keyval -device options before JSON ones,
                  # i.e. before the PCI bridge exists ("Bus pci.16 not found").
                  "-device", json.dumps({"driver": "ivshmem-plain", "id": f"lgdev{n}", "memdev": f"lgmem{n}",
                                         "bus": f"pci.{bus}", "addr": f"{slot:#x}"}, separators=(",", ":"))):
            ET.SubElement(cmd, f"{{{Q}}}arg", value=x)
    if not sizes:  # already on
        for o in ours:
            m = re.search(r"mem-path=/dev/kvmfr(\d+),size=(\d+)M", o)
            if m:
                sizes[int(m[1])] = int(m[2])
else:
    for o in ours:
        m = re.search(r"mem-path=/dev/kvmfr(\d+),size=(\d+)M", o)
        if m:
            sizes[int(m[1])] = int(m[2])
        m = re.search(r"\"id\":\"lgdev(\d+)\".*\"bus\":\"pci\.(\d+)\",\"addr\":\"(0x[0-9a-f]+)\"", o)
        if m:
            n = int(m[1])
            s = ET.SubElement(devs, "shmem", name="looking-glass" + (f"-{n}" if n else ""))
            ET.SubElement(s, "model", type="ivshmem-plain")
            ET.SubElement(s, "size", unit="M").text = str(sizes.get(n, 256))
            ET.SubElement(s, "address", type="pci", domain="0x0000", bus=f"{int(m[2]):#04x}", slot=m[3], function="0x0")
    # the "-object"/"-device" before each of ours, then ours
    drop = {i for i, a in enumerate(args) if a.get("value") in ours}
    drop |= {i - 1 for i in drop}
    for i in sorted(drop):
        cmd.remove(args[i])
    if len(cmd) == 0:
        dom.remove(cmd)
if sorted(sizes) != list(range(len(sizes))):
    sys.exit(f"looking-glass devices are not numbered 0..N-1: {sorted(sizes)}")
print(",".join(str(sizes[n]) for n in sorted(sizes)), file=open(3, "w"))
sys.stdout.write(ET.tostring(dom, encoding="unicode"))
' "$1"
}

# Adds ("add") or removes ("del") /dev/kvmfr0..$2-1 in qemu.conf's cgroup_device_acl, uncommenting it if needed.
acl() {
    sudo python3 -c '
import re, sys
path, mode, count = sys.argv[1], sys.argv[2], int(sys.argv[3])
text = open(path).read()
default = ["/dev/null", "/dev/full", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/ptmx", "/dev/kvm", "/dev/userfaultfd"]
m = re.search(r"^cgroup_device_acl\s*=\s*\[(.*?)\]", text, re.M | re.S)
devs = re.findall(r"\"([^\"]+)\"", m[1]) if m else default
devs = [d for d in devs if not re.fullmatch(r"/dev/kvmfr\d+", d)]
if mode == "add":
    devs += [f"/dev/kvmfr{i}" for i in range(count)]
line = "cgroup_device_acl = [ " + ", ".join(f"\"{d}\"" for d in devs) + " ]"
text = text[:m.start()] + line + text[m.end():] if m else text.rstrip("\n") + "\n" + line + "\n"
open(path, "w").write(text)
' "$qemu_conf" "$1" "$2"
}

xml=$(v dumpxml --inactive "$vm")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ "${1:-}" = --remove ]; then
    convert off <<<"$xml" >"$tmp/vm.xml" 3>"$tmp/sizes"
    count=$(tr ',' '\n' <"$tmp/sizes" | grep -c . || true)
    if [ "$count" -gt 0 ]; then
        v define "$tmp/vm.xml" >/dev/null
        echo "VM: back to /dev/shm at its next start"
        # setup-vm.sh's shm files
        for ((i = 0; i < count; i++)); do
            f=/dev/shm/looking-glass; [ "$i" -gt 0 ] && f+=-$i
            [ -e "$f" ] || install -m 0660 -g kvm /dev/null "$f"
        done
    fi
    sudo rm -f /etc/modules-load.d/kvmfr.conf /etc/modprobe.d/kvmfr.conf /etc/udev/rules.d/99-kvmfr.rules
    acl del 0
    sudo systemctl try-restart libvirtd virtqemud
    if grep -qx "$vm" <<< "$(v list --name)" && [ "$count" -gt 0 ]; then
        echo "The module stays loaded until the VM stops (it still uses it); then: sudo modprobe -r kvmfr"
    else
        sudo modprobe -r kvmfr 2>/dev/null || true
    fi
    sudo dkms remove "kvmfr/$ver" --all 2>/dev/null || true
    sudo rm -rf "/usr/src/kvmfr-$ver"
    echo "kvmfr removed"
    exit 0
fi

convert on <<<"$xml" >"$tmp/vm.xml" 3>"$tmp/sizes"
sizes=$(cat "$tmp/sizes")
[ -n "$sizes" ] || { echo "the VM has no looking-glass IVSHMEM devices: run setup-vm.sh first" >&2; exit 1; }
count=$(tr ',' '\n' <<<"$sizes" | grep -c .)

echo "1/4 Module (DKMS, kvmfr $ver from $src)"
sudo rm -rf "/usr/src/kvmfr-$ver"
sudo cp -r "$src" "/usr/src/kvmfr-$ver"
# Clang-built kernels (CachyOS) need LLVM=1, which DKMS doesn't always pass.
sudo sed -i 's|^MAKE\[0\]=.*|MAKE[0]="make KDIR=${kernel_source_dir} $(grep -qs ^CONFIG_CC_IS_CLANG=y ${kernel_source_dir}/.config \&\& echo LLVM=1)"|' \
    "/usr/src/kvmfr-$ver/dkms.conf"
sudo dkms remove "kvmfr/$ver" --all &>/dev/null || true
sudo dkms install "kvmfr/$ver"

echo "2/4 Devices: $count x /dev/kvmfrN ($sizes MiB)"
options="options kvmfr static_size_mb=$sizes"
changed=$([ "$(cat /etc/modprobe.d/kvmfr.conf 2>/dev/null)" = "$options" ] || echo 1)
echo kvmfr | sudo tee /etc/modules-load.d/kvmfr.conf >/dev/null
echo "$options" | sudo tee /etc/modprobe.d/kvmfr.conf >/dev/null
echo "SUBSYSTEM==\"kvmfr\", OWNER=\"$USER\", GROUP=\"kvm\", MODE=\"0660\"" | sudo tee /etc/udev/rules.d/99-kvmfr.rules >/dev/null
sudo udevadm control --reload
# The module doesn't show its sizes: reload when its options changed (not possible while the VM uses it).
if [ -n "$changed" ] && [ -e /sys/module/kvmfr ]; then
    sudo modprobe -r kvmfr || echo "kvmfr is in use: the new sizes apply after the VM stops and 'sudo modprobe -r kvmfr'" >&2
fi
sudo modprobe kvmfr
sudo udevadm settle
ls -l /dev/kvmfr*

echo "3/4 libvirt: /dev/kvmfr* in $qemu_conf's cgroup_device_acl"
acl add "$count"
sudo systemctl try-restart libvirtd virtqemud

echo "4/4 VM: IVSHMEM on /dev/kvmfr*"
v define "$tmp/vm.xml" >/dev/null
if grep -qx "$vm" <<< "$(v list --name)"; then
    echo "Done. The VM switches at its next start (shut it down and start it again)."
else
    echo "Done."
fi
