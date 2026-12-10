<p align="center"><img src="assets/winapps-gui.svg" alt="WinApps Wrapper logo" width="128"></p>

<h1 align="center">WinApps Wrapper</h1>

A desktop app for [WinApps](https://github.com/winapps-org/winapps): run Windows programs as if they were Linux apps,
without touching a terminal. It sets up the Windows VM, installs WinApps, adds Windows apps to your Linux menu and keeps
the drivers in Windows up to date.

WinApps itself stays unmodified. The wrapper only uses the settings WinApps already has (`~/.config/winapps/winapps.conf`
and its `FREERDP_COMMAND` hook), so `winapps-setup` and WinApps updates keep working as usual.

## Screenshots

| Apps | Virtual machine |
|---|---|
| ![Apps: the Windows apps WinApps found, opened with one click](assets/screenshots/apps.png) | ![A VM: live CPU, memory, GPU, disk and network use, storage, viewer and resources](assets/screenshots/vm.png) |
| **Settings** | **New Windows VM** |
| ![Settings: winapps.conf with an explanation per field, WinApps install state](assets/screenshots/settings.png) | ![New Windows VM: engine, Windows version, memory, cores and disk](assets/screenshots/newvm.png) |

## What it does

- **Checks this computer:** sees whether QEMU/KVM, libvirt, UEFI firmware, TPM, Docker or Podman are installed and
  running, and whether you're in the right groups. One button installs what's missing with your distro's package
  manager (Arch, Debian/Ubuntu, Fedora, openSUSE).
- **Installs WinApps:** the AppImage carries a tested WinApps version and installs it offline with WinApps' own
  `setup.sh`. You can also install the latest from GitHub, or uninstall it, from Settings.
- **Creates the Windows VM:** pick a Windows edition (10, 11, LTSC, Server…) and an engine: libvirt (QEMU/KVM), Docker
  or Podman.
- **Manages the VM:** start/stop, storage, CPU and memory, USB devices, snapshots, shared folders, maintenance.
- **Manages apps:** lists the Windows apps WinApps found and opens them, or the full Windows desktop.
- **Two ways to show apps:**
  - **RDP (FreeRDP):** WinApps' default, every app in its own window.
  - **Looking Glass:** the app's picture comes straight from the VM's video memory, which is faster and better for games
    and graphics apps. Each app still gets its own Linux window. This needs the `shareframe` add-on (included).
- **Drivers & updates:** shows what's installed in Windows against what the AppImage ships (the ShareFrame vGPU driver,
  the Looking Glass display driver, the app launch script) and updates it all with one button.
- **Settings:** edits `winapps.conf` with explanations for each field, and has a "Reset to defaults" that keeps your
  login and VM details (a backup is written first).

## Run it

1. Download `WinApps_Wrapper-<version>-x86_64.AppImage` from this repo's Releases page, or build it (see below).
2. Make it executable and start it:
   ```sh
   chmod +x WinApps_Wrapper-x86_64.AppImage
   ./WinApps_Wrapper-x86_64.AppImage
   ```
3. Follow the app:
   - If WinApps isn't installed, it offers to install it.
   - If this computer is missing parts for the VM, the New VM page lists them with a button to install them.
   - Create the VM, wait until Windows is set up, then add apps from the VM tab.

At start the AppImage copies its helper files (Looking Glass client, patched xfreerdp, scripts, Windows drivers,
WinApps) to `~/.local/share/winapps-wrapper/`, because WinApps runs them after the AppImage has closed. A new AppImage
version replaces them.

Requirements: Linux x86_64 with KVM (a CPU with virtualization turned on in the BIOS/UEFI). Everything else the app
can install for you.

## Build it

### Run from source

Needs Rust 1.85 or newer.

```sh
cargo run --release
```

Run this way, the app has no bundled files: Looking Glass mode needs the add-on set up by hand (`WA_LOOKINGGLASS` and
`FREERDP_COMMAND` in `winapps.conf`, see [shareframe/README.md](shareframe/README.md)), or an AppImage started once so
its files are in `~/.local/share/winapps-wrapper/`.

### Build the AppImage

Clone with the Looking Glass and FreeRDP submodules (`git clone --recurse-submodules …`; in an existing clone: `git submodule
update --init --recursive`). The build fetches it itself if it's missing.

Needs Podman or Docker. The build runs in an Ubuntu 22.04 container, so the AppImage runs on older distros too.

```sh
packaging/appimage/build.sh
```

The result is `dist/WinApps_Wrapper-x86_64.AppImage`. The build compiles the patched Looking Glass client and FreeRDP
from the patch sets in `shareframe/patches/` and caches downloads in `~/.cache/winapps-wrapper-appimage`.

Options:

| Option | What it does |
|---|---|
| `--vgpu <file.zip>` / `--no-vgpu` | The ShareFrame vGPU driver release to include, or none. |
| `--lg-idd <folder>` | The Looking Glass Windows display driver build to include. |
| `--winapps <commit>` / `--no-winapps` | The WinApps commit to include (default: the one in `packaging/appimage/WINAPPS`), or none. |
| `WINAPPS_SRC=<path>` | A WinApps git checkout to take it from (default: `~/Coding/winapps`, else a fresh clone in the cache). |
| `SHAREFRAME=<path>` | Another copy of the add-on (default: `shareframe/`). |
| `OUT=<path>` | Where the AppImage goes (default: `dist/`). |
| `ENGINE=docker` | Build with Docker even if Podman is installed. |

### Release

The workflow **AppImage release draft** (`.github/workflows/appimage.yml`, started from the Actions tab) builds the
AppImage on GitHub and attaches it to a draft release `v<version>`, the version in `Cargo.toml`. Running it again
replaces the draft's AppImage. Publish the draft when it's ready; for the next release, raise the version in
`Cargo.toml` first. The GitHub build has neither Windows driver (the ShareFrame vGPU and the Looking Glass display
driver): RDP works without them. It only drafts an AppImage that passes the smoke test (below).

### Tests

The workflow **CI** (`.github/workflows/ci.yml`) runs on every push and pull request:

| Job | Checks |
|---|---|
| Rust | `cargo clippy -D warnings` and the unit tests |
| Scripts | shellcheck on every shell script, the Windows PowerShell scripts parse, the tray script compiles, the Windows tray helpers build with MinGW (`-Werror`) |
| Patches | every patch applies to the pinned Looking Glass and FreeRDP |
| AppImage | builds it, then runs the smoke test with an empty libvirt VM, so the VM page is tested too |
| Distros | the smoke test on Ubuntu 22.04, Debian 12, Fedora, Arch Linux and openSUSE Tumbleweed (no fonts installed) |

The smoke test (`packaging/appimage/smoke-test.sh <AppImage> [screenshot folder]`) runs locally as well. It checks
the AppImage's contents: every library is found, xfreerdp and the Looking Glass client start, and the bundled
WinApps works. Then it starts the GUI in its own Xvfb with its own HOME, so nothing appears on your screen and your
settings aren't touched. The GUI must start for the first time and then show every page without exiting or
panicking. CI keeps the screenshots as artifacts. Anything that needs Windows itself is not covered: RDP sessions,
Looking Glass frames, the drivers.

## Repo layout

| Path | What's there |
|---|---|
| `src/` | The app (Rust, [egui](https://github.com/emilk/egui)). |
| `packaging/appimage/` | The AppImage build (container, build scripts, `AppRun`) and its smoke test. |
| `shareframe/` | The WinApps add-on for Looking Glass and the ShareFrame vGPU: scripts, Windows guest scripts and the Looking Glass and FreeRDP patch sets. See [shareframe/README.md](shareframe/README.md). |
| `shareframe/looking-glass/`, `shareframe/freerdp/` | [Looking Glass](https://github.com/gnif/LookingGlass) and [FreeRDP](https://github.com/FreeRDP/FreeRDP) as git submodules: upstream, unmodified, at the releases our patches are for. The build applies `shareframe/patches/looking-glass/` and `shareframe/patches/freerdp/` to copies. |
| `assets/` | Icons and screenshots. |

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).

The AppImage also contains other projects under their own licenses: [WinApps](https://github.com/winapps-org/winapps)
(AGPL-3.0, unmodified), [Looking Glass](https://github.com/gnif/LookingGlass) (GPL-2.0-or-later, patched: see
`shareframe/patches/looking-glass/`) and [FreeRDP](https://github.com/FreeRDP/FreeRDP) (Apache-2.0, patched: see
`shareframe/patches/freerdp/`). Their license texts, and those of the Rust crates and the libraries bundled with it, are in the
AppImage under `usr/share/winapps-wrapper/licenses/` (also copied to `~/.local/share/winapps-wrapper/licenses/`).
