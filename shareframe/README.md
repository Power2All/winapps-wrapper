# winapps-shareframe

A separate add-on for [WinApps](https://github.com/winapps-org/winapps): Looking Glass windows and the ShareFrame
Virtual Display Driver (vGPU, `~/Coding/vGPU_Driver`). WinApps itself is used unmodified: the add-on plugs in through
WinApps' own `FREERDP_COMMAND` setting (see below), so `winapps-setup` and updates work as usual.

Looking Glass is patched: `patches/looking-glass/` (client and Windows IDD driver) against the submodule
`looking-glass/`, upstream [gnif/LookingGlass](https://github.com/gnif/LookingGlass) unmodified, pinned to the
release the patches are made for (now B8-rc1). FreeRDP likewise: `patches/freerdp/` against the submodule
`freerdp/`, upstream [FreeRDP/FreeRDP](https://github.com/FreeRDP/FreeRDP), pinned to 3.34.1.
`./check-upstream.sh looking-glass|freerdp <version>` replays the patches onto a newer release and reports per patch
whether it carries over, is already upstream, or conflicts.

### Working on the patches

The same for both; Looking Glass shown (FreeRDP: `freerdp/` and `patches/freerdp/`, build with `./build-freerdp.sh`).

```sh
git submodule update --init --recursive shareframe/looking-glass   # once, after cloning
cd shareframe/looking-glass
git switch -c my-work
for p in ../patches/looking-glass/0*.patch; do git apply --index "$p" && git commit -qm "$(basename "$p" .patch)"; done
# change, build (client: cmake -S client -B client/build && cmake --build client/build), commit, then export
# each commit back as a patch: git diff <commit>~ <commit> > ../patches/looking-glass/00NN-name.patch
```

To move to a newer release: `./check-upstream.sh looking-glass <tag>` first, then check the new tag out in the
submodule (`git -C shareframe/looking-glass checkout <tag> && git -C shareframe/looking-glass submodule update
--init --recursive`) and commit the submodule. The builds (the AppImage's and `./build-freerdp.sh`) apply the patches
to a copy of the submodule as it is checked out, so switch back to the pinned commit (`git submodule update`) before
building.

The WinApps Wrapper AppImage (`~/Coding/winapps-wrapper/packaging/appimage/build.sh`) carries all of this: the
patched client and xfreerdp built from these patch sets, the scripts, the kvmfr module source and the vGPU driver
release. At start it copies them to `~/.local/share/winapps-wrapper/` (`bin/`, `lib/`, `shareframe/`, `vgpu/`), the
fixed path WinApps' `FREERDP_COMMAND` points at. The scripts prefer those copies (`../bin` next to them) and fall back
to the development trees.

## Looking Glass mode

Apps open in the Looking Glass client instead of FreeRDP windows. They run in Windows' console session, the one
Looking Glass shows, not in RDP sessions.

- **`lg-freerdp`:** a FreeRDP stand-in. With `FREERDP_COMMAND` pointing at it, WinApps runs it with FreeRDP's
  arguments; it loads `lookingglass.sh` and calls `waLookingGlass` with them.
- **`lookingglass.sh`:** sends the program to Windows through the QEMU guest agent and the task `WinAppsLaunch`, and
  starts the client if it isn't running.
- **`setup-vm.sh`:** one-time VM setup, run with the VM running. It adds IVSHMEM (128 MB), the guest agent channel and
  SPICE on 127.0.0.1:5910. It also runs `guest/provision.bat` in Windows: virtio-serial and IVSHMEM drivers, the guest
  agent, the Looking Glass host, the launch task and automatic sign-in.
- **Client:** `~/Coding/LookingGlass-B8rc1` (branch `shareframe-b8rc1`: tag B8-rc1 + our 21 patches, one commit
  each), built in `client/build`. The Windows side (IDD, helper, mouse filter) is built from the same branch.
  Dropped on 2026-12-09: 0003 (VM stats overlay) and 0007 (transparency); both were client-only.
  `~/Coding/LookingGlass` (branch `shareframe-next`, gnif-next c96feb1) is the previous base. The 135 gnif-next
  commits after B8-rc1 are mostly its network transport and virtual audio driver, which we don't use.
  Four of them our vGPU frame path needs, carried as patches 0019-0022 (`upstream-*`; drop them once a release
  has them: `check-upstream.sh` then reports them as "upstream").

In `~/.config/winapps/winapps.conf`:
```sh
FREERDP_COMMAND="$HOME/Coding/winapps-wrapper/shareframe/lg-freerdp"   # leave unset for normal FreeRDP windows
WA_LOOKINGGLASS="$HOME/Coding/winapps-wrapper/shareframe/lookingglass.sh"   # where the WinApps GUI finds the add-on
# optional: LG_CLIENT, LG_SHM, LG_SPICE_PORT, LG_ARGS (see lookingglass.sh)
# The WinApps GUI sets FREERDP_COMMAND (and its own marker WAVIEWER="looking-glass") when you pick Looking Glass.
```

**Looking Glass mode and RDP mode don't mix in one VM.** Looking Glass needs the console signed in, so
`provision.bat` turns on automatic sign-in. Windows client editions allow only one interactive session, though. A
WinApps RemoteApp (RDP mode) for the same user then lands on that console desktop and its program never starts. To go
back to RDP mode, turn automatic sign-in off (`AutoAdminLogon` = 0 under
`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon`) and restart Windows. RDP also takes over the console
session, and Looking Glass then shows the lock screen until Windows restarts.

`/dev/shm/looking-glass` is gone after a host reboot. To recreate it at boot (once, needs sudo):
```sh
echo "f /dev/shm/looking-glass 0660 $USER kvm -" | sudo tee /etc/tmpfiles.d/10-looking-glass.conf
# one more line per extra monitor (LG_MONITORS=2 -> looking-glass-1, ...):
echo "f /dev/shm/looking-glass-1 0660 $USER kvm -" | sudo tee -a /etc/tmpfiles.d/10-looking-glass.conf
```
The files are created empty, and QEMU sizes them at VM start (256 MB each).

**Optional, for games: the kvmfr module** (`./kvmfr.sh`, or the WinApps GUI's "Low-latency frames" checkbox). The
shared memory then comes from Looking Glass' kernel module (`/dev/kvmfr0`, `/dev/kvmfr1`, ...) instead of `/dev/shm`
files, and the client hands each frame to the GPU (DMA-BUF) without copying it first: less CPU and memory bandwidth per
frame, a little less latency. The script builds the module with DKMS from `~/Coding/LookingGlass/module` (rebuilt on
kernel updates, with LLVM=1 on clang-built kernels such as CachyOS'), adds a udev rule, puts the devices in libvirt's
`cgroup_device_acl` and swaps the VM's `<shmem>` devices for QEMU arguments at the same PCI addresses (Windows sees
the same devices). The VM switches at its next start; `lookingglass.sh` uses whatever the running VM uses.
`./kvmfr.sh --remove` undoes it.

### One native Linux window per app (in progress)

What the user asked for (2026-11-30):
- Each app is its own Linux window.
- Apps that draw their own frame (e.g. FL Studio) show only that frame: the client runs borderless.
- Moving the window is smooth, including to another Linux screen.
- Resizing works from the app's edges.
- Minimize and maximize behave like native Linux actions.

How:
1. **Per app (`LG_PER_APP=1`, `LG_MONITORS>=2`):** the app runs on its own IDD monitor, which is exactly the
   app's size.
   - `guest/launch-app.ps1` fits the app to that monitor: restored, not maximized, so its own frame stays visible.
   - `lookingglass.sh` opens a borderless client for that monitor, titled with the app's name. The monitor follows
     the window's size (`win:setGuestRes`).
   - When the app exits, its window closes. Closing the window moves the app back to the desktop.
   - Needs IDD patch 0004: per-monitor input, resolution and cursor warp.
   - **Crop mode (default, `LG_CROP=1`, patch 0010):** resizing used to change the app monitor's
     resolution at every step (a few hundred ms each). Now the monitor keeps one size (the largest Linux screen, at most
     `LG_CROP_MAX` = 5120x2880 so frames fit the 256 MB IVSHMEM; it needs ShareFrame 58207 or later, since older
     builds break Windows' compositor on monitors over 64 MB of backing;
     `win:cropMonitor`), the app keeps its own size on it (`launch-app.ps1 -Crop` only keeps its frame on the
     monitor), the helper reports the app's visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`, hooked per app process)
     and the client (`win:cropToWindow`) shows just that frame, 1:1. Resizing the Linux window asks the helper for
     that frame size: one `SetWindowPos`, live. When the app resizes itself, the Linux window follows.
   - **Maximize and per-screen scale (patch 0011):** Windows maximizes an app to its monitor, not to the Linux
     screen. So a maximized app is resized to its maximized Linux window and stays maximized, and the client never
     shrinks a maximized window to the app's size. Each resize request also carries the Linux screen's scale (DP-1:
     175%). The helper sets that monitor's Windows scale to match, so apps are the same size as native ones. It uses
     the undocumented DisplayConfig DPI calls that Windows Settings uses.
   - **Hover, edges and closing (client patch 0012):** a seamless window takes the pointer on hover, like a native
     one: Windows gets the motion and its cursor shows, without a click to focus first. The keyboard still follows
     focus. Windows' resize borders lie outside the cropped frame, so the window's outer 5 pixels resize it instead,
     with a resize cursor. When the app's window goes away for 1.5 s (after its first 10 s, which are left to splash
     screens), the Linux window closes; before, it waited for the launcher's 15 s replacement-window grace.
   - **Native cursor (client patch 0013, `win:nativeCursor`, on by default):** Windows' cursor image becomes the real
     Linux pointer (Wayland: a cursor surface sized through the viewporter), so KDE moves it with the mouse, with no
     frame of lag and the right size on every screen (guest pixels per window unit). Shape and visibility changes go
     straight from the cursor thread to the compositor. Captured (relative) input, as in games, still draws it
     in the window. Windows' inverting cursor pixels show as black.
   - **Smooth resizing (patch 0014):** the helper posts only the newest asked-for size and waits until the app has
     applied the last one (its next location change, or a second), so a slow app (Explorer at 175 %) never works
     through a backlog behind the mouse. The client doesn't follow sizes the app reports while KDE resizes the window
     (xdg "resizing" state) or within 0.5 s of asking, and asks for the final size once the drag ends. The desktop
     window also sends its screen's scale, which the helper applies to the desktop monitor.
   - **Window geometry and the app's icon (client patch 0016):** once the client sizes its window itself (following
     the app), it set the Wayland window geometry but never updated it after KDE resized the window, so a drag
     snapped back when it ended and a maximized window came back small after minimizing. It now follows every
     configured size. `win:icon` (square premultiplied ARGB8888 file) sets the taskbar icon through
     xdg-toplevel-icon; `lookingglass.sh` fetches the program's icon from Windows once (`SHDefExtractIcon`, 128 px,
     cached in `~/.cache/winapps-shareframe/icons`), so `winapps manual <exe>` gets the app's icon too.
   - **Faster close (client patch 0017):** after the app's last window is gone, the Linux window waits 0.3 s
     (was 1.5 s) for a replacement before closing; until then it shows the app's empty, black monitor.
   - **Opens at the app's size (client patch 0018):** the window takes the app's first window size, always. Before,
     a size the app reported within 0.5 s of the client's startup request was ignored as "catching up", so the
     window could stay at the client's default 1024x768.
   - **No console windows:** Windows 11 opens consoles in Windows Terminal, which ignores `-WindowStyle Hidden`, and
     the console session is what Looking Glass shows. The launch tasks and WinApps' TimeSync task run through
     `conhost.exe --headless` (set by `guest/provision.bat`).
2. **Seamless protocol:** on Wayland a window can't move itself, so the compositor must do it, started at a mouse
   press.
   - **Move / resize (patch 0008):** dragging an app's title bar or edge starts Windows' own move
     loop. The IDD helper hooks its start (`EVENT_SYSTEM_MOVESIZESTART`), asks the window what was grabbed
     (`WM_NCHITTEST`: caption or which edge) and sends it through the IDD, over that monitor's LGMP pointer queue
     (`CURSOR_FLAG_MOVESIZE`), to that app's client. Once the pointer has moved 4 px with the button down, the
     client releases the button in Windows and hands the drag to KDE (`xdg_toplevel_move` / `xdg_toplevel_resize`
     from the press). A click, or a double click on the title bar, stays Windows'. The monitor then follows the
     window's new size and `launch-app.ps1` refits the app (also when Windows' drag shifted it a little).
   - **Window state (patch 0009):** minimize, maximize and restore are mirrored both ways. The helper polls each
     app monitor's window (4×/s; Windows has no maximize event) and reports changes over the same pointer-queue
     message; the client minimizes or (un)maximizes its window. A Linux-side maximize/restore goes back as a new
     client message (`KVMFR_MESSAGE_WINDOWSTATE`) through the IDD to the helper, which maximizes/restores the app,
     so its own button shows the right state. Minimizing in Windows minimizes the Linux window and Windows shows the
     app again, ready for its return. Focusing a Linux window makes its app Windows' foreground window, so typing
     goes to the right app.
   - A double click on an app's title bar and its own min/max/close buttons stay the app's; their effect comes back
     as a state change. Not mirrored yet: a Linux-side minimize (the app keeps running as it is).
3. **Monitors on demand:** IDD monitors are added and removed per app, instead of a fixed `Monitors` count.

### Plan: one Linux window per app (chosen 2026-11-30)

Each app gets its own virtual monitor, sized to its window, captured by its own Looking Glass host instance and shown
in its own client.

- **ShareFrame (driver session):** viogpu3d gets N outputs, which it lacks today (MAX_VIEWS = 1). That means per-head
  modes set from Windows, heads enabled and disabled at runtime, and presents per output. Estimate: a few days.
- **QEMU:** `max_outputs` on virtio-vga-gl, plus one IVSHMEM device per monitor (`/dev/shm/looking-glass-N`).
- **Looking Glass host (B8-rc1):** `os:shmDevice=N` picks the IVSHMEM device and `dxgi:output=N` the monitor. Both can
  be set on the command line, and there is no single-instance lock. The service starts only one host
  (`service.c`), so the extra ones come from our launcher, or from a small service patch.
- **Input:** each client can send input over LGMP, its own shared memory (`client/transports/LGMP/input.c`; SPICE is
  only the fallback). QEMU's SPICE server takes one client, so the extra clients run with `spice:enable=no`. In the
  first test the host didn't offer LGMP input ("Using Input: SPICE"); check this in the prototype.

**The alternative under test: Looking Glass's own display driver (the IDD).** B8's docs recommend the IDD
(`idd/LGIdd`). It makes one virtual monitor per device, sized to the client window (`win:setGuestRes`), with input over
LGMP. N devices would give N monitors, after a small patch: today `shmDevice` is one global registry value.
- **Tested 2026-11-30 on ShareFrame 58204, stock host:** the IDD picks ShareFrame as its render adapter, but its D3D11
  device fails with `0x887A0004`.
- **Why:** it requires feature level 11_1 (for D3D12 interop), and on a stock host the classic route offers 11_0.
- **Spike test with the patched host:** 11_1 works there (ShareFrame setup 58245 or later). But then
  `ID3D12Device::OpenSharedHandle` fails every frame: ShareFrame's D3D12 (vkd3d-proton on Venus) can't open classic
  D3D11 resources yet, and making it able to is 3–5 days of driver work.
- **Chosen instead:** a D3D11-only frame path in the IDD (our patch). It copies the swap-chain surface to a staging
  texture, maps it, and copies it into IVSHMEM, with no D3D12. In that mode the IDD accepts feature level 11_0, so it
  runs on a stock host. The patched virglrenderer is then optional, for speed only.
  - **Staging textures:** use two, alternately. On ShareFrame a staging `Map` is a host read-back taking a few ms per
    frame.
  - **Driver requirements:** ShareFrame setups with Mesa 0137 (no drop to 10_0 when an IDD adapter view exists) and
    0138 (`WUDFHost.exe` always stays on the classic route).
  - **If the patched virglrenderer is wanted later,** load it per VM so nothing system-wide changes:
    1. Copy the build to `/usr/local/lib/shareframe-vgpu` (sudo).
    2. Add `<qemu:env name='LD_LIBRARY_PATH' value='/usr/local/lib/shareframe-vgpu'/>` and
       `RENDER_SERVER_EXEC_PATH` to the domain's `qemu:commandline`.
- **Installing it:** the IDD is installed but its device is disabled. To install silently, add its signer
  (HostFission) to TrustedPublisher first, or `LGIddInstall` fails with `0xe0000242`. Only one server may use the
  shared memory, so the legacy host service must be off while the IDD runs.

**State of RDPWindows (2026-12-01):** the Looking Glass server is the IDD built from `gnif-next` c96feb1 +
`patches/looking-glass/0001`–`0005`, with `Monitors=2`. The driver session built it on its spike; the build folder
is `~/shareframe-gpu-spike/lg-build/results-patched5/build`. Its signer (the WDK test certificate, self-signed) is in
Root and TrustedPublisher.
- ShareFrame 58444 with the patched virglrenderer (FL 11_1). D3D12 interop still fails on the IDD's first frame
  (`0x8007000E`), so it uses the D3D11 frame path; on a stock host it runs at FL 11_0 the same way.
- Input and clipboard go over LGMP, with SPICE off.
- The legacy host (B8-rc1) is installed but disabled.
- `setup-vm.sh` still installs the legacy host. Switching it to the IDD build is open; there's no download for a
  patched IDD.
- The client was `client/build-next` (gnif-next); since 2026-12-02 `lookingglass.sh` defaults to the B8-rc1 build.
- Patch 0005: the helper never saves its LG-only topology to the display database, so
  `ChangeDisplaySettings(NULL)` (a fullscreen app exiting) dropped a monitor to Windows' default mode (1280x1024).
  The helper now asks for the client's mode again when a monitor falls back to its registry mode.
- Patch 0006 (installed 2026-12-01, `pnputil` package oem8.inf): Windows maps an absolute mouse (LGInput's, and QEMU's tablet too) onto the
  primary monitor only, so with 2+ monitors the pointer drifts sideways and leaves the window at about half its
  width. `LGMouFilter`, a small KMDF upper filter on `HID\LGInput&Col01`, marks its moves `MOUSE_VIRTUAL_DESKTOP`
  so they span every monitor, as the IDD's per-monitor mapping (0004) expects.
  Install: `pnputil /add-driver LGMouFilter.inf /install` (build: `~/shareframe-gpu-spike/lg-build/results-mouflt`).
  It stays in the driver store, so reinstalling the IDD/LGInput picks it up again. QEMU's usb-tablet isn't filtered;
  it's idle while SPICE is off.

Not done yet:
- **Opening Linux files:** RDP's `\\tsclient\home` doesn't exist without RDP, so this needs virtiofs or SMB.
- **Seamless moving, resizing, minimize and maximize** (see above).

## RDP mode: patched xfreerdp

Stock xfreerdp only lets you grab Windows' own 1-2 px border to resize a RemoteApp window, and Windows sees the new
size only after you let go (no FreeRDP setting changes that: tried the SDL client, `+window-drag`, Windows-side
dragging via `/tune:FreeRDP_RemoteAppFeatureFlags`, and turning off resize margins). `patches/freerdp/` adds what the
Looking Glass client does: a 5 px band inside each edge shows a resize cursor and hands a press to the window
manager, which resizes the window while Windows follows live.

`./build-freerdp.sh` builds it (the submodule `freerdp/` plus `patches/freerdp/`) into `~/.local/opt/freerdp-shareframe`. The WinApps GUI then points WinApps'
`FREERDP_COMMAND` at it in RDP mode (and at `lg-freerdp` in Looking Glass mode), so WinApps stays unpatched.

## Tray icons (Looking Glass and RDP)

`tray/` shows Windows' notification-area icons in the Linux tray (StatusNotifierItem: KDE, and GNOME with the
AppIndicator extension), with their tooltips, and sends left, middle and right clicks back. It doesn't depend on
the display mode: it talks over the VM's network, so it works the same under Looking Glass and RDP.

- **Windows:** `traybridge.exe` (logon task `WinAppsTray`) hooks the taskbar's `Shell_TrayWnd`. `trayhook.dll` is
  loaded into Explorer and copies every `Shell_NotifyIcon` call to it, and Explorer still handles them. At start it
  broadcasts `TaskbarCreated`, so every app re-adds its icons. Explorer's own icons (volume, network) are left out.
  It listens on TCP 47800 (firewall: local subnet only) and wants a token first.
- **Linux:** `winapps-tray` (autostart) connects to the VM (RDP_IP, else libvirt's DHCP lease) and puts each icon
  on its own D-Bus connection, so the tray drops it as soon as it goes. When the VM stops or vanishes, all icons go
  within ~25 s (TCP keepalive); they come back when it's up again.
- **Install:** `tray/install.sh` (`--remove` undoes it). It needs the QEMU guest agent and MinGW-w64.
- **Limits:**
  - An icon whose app only ever updates it after we start (Windows Security) has no click target until that app
    re-adds it.
  - In Looking Glass mode, menus and windows a click opens show on the Windows desktop, not on Linux, until new
    windows get their own Linux window (next step).
  - Scrolling, balloon notifications and the overflow order aren't passed on.

## What this setup needs outside WinApps

- **WinApps install:** `~/.local/bin/winapps-src` is a symlink to the clone `~/Coding/winapps`.
- **`~/.config/winapps/winapps.conf`:** `WAFLAVOR="libvirt"`, `VM_NAME="RDPWindows"`, `RDP_IP` left unset, and
  `export LIBVIRT_DEFAULT_URI="qemu:///system"`. The export applies to WinApps only, so session VMs keep their default.
- **VM `RDPWindows`** (qemu:///system): Windows 11 Pro, installed unattended (based on dockur's `win11x64.xml`).
  - Secure Boot is off and test mode is on, for the test-signed driver.
  - The NIC is an e1000e on the `default` NAT network.
  - The GPU comes from `~/Coding/vGPU_Driver/host/gpu-host-setup.sh libvirt RDPWindows --connect qemu:///system --venus
    --headless-gl --rendernode /dev/dri/renderD128`. That gives virtio-vga-gl with Venus and egl-headless. The QXL
    version's XML is in `~/.local/share/winapps/RDPWindows-20261129-220840.xml`.
- **`/etc/libvirt/qemu.conf`:**
  - `seccomp_sandbox = 0`: Venus' render server can't start inside the sandbox.
  - `cgroup_device_acl` = libvirt's default list plus `/dev/nvidia0`, `/dev/nvidiactl`, `/dev/nvidia-modeset`,
    `/dev/nvidia-uvm` and `/dev/nvidia-uvm-tools`. Without these, NVIDIA's EGL fails with `EGL_NOT_INITIALIZED`.
- **UFW:**
  - `ufw allow in on virbr0 to any port 67 proto udp`
  - `ufw allow in on virbr0 to any port 53`
  - `ufw route allow in on virbr0`

  Without these, the VM gets no DHCP lease and WinApps can't find it.
- **WinApps Launcher (tray menu):** an unmodified clone in `~/Coding/winapps-launcher`, not inside `winapps-src` as
  its README suggests, because that folder is the WinApps repo. It needs `yad`.
  - Its menu entry `~/.local/share/applications/winapps-launcher.desktop` sets `LIBVIRT_DEFAULT_URI=qemu:///system`
    and the working directory (icons use `./icons`). The launcher only reads `WAFLAVOR` and `VM_NAME` from
    `winapps.conf` and doesn't source it, so the export there never reaches its `virsh` calls.
  - Its "Windows" item runs `winapps windows`, which shows the Looking Glass window in Looking Glass mode. Its
    "Kill FreeRDP" item does nothing there.
