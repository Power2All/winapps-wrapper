#!/usr/bin/env bash
# Runs inside the build container (build.sh starts it): builds the GUI, the patched Looking Glass client and the
# patched xfreerdp, adds the vGPU release and the Looking Glass Windows driver, gathers the libraries and packs WinApps_Wrapper-x86_64.AppImage into /out.
#   /src/wrapper, /src/shareframe: the two projects (read-only); /vgpu: the ShareFrame release, /lg-idd: the Looking
#   Glass Windows driver, /winapps: WinApps (each may be empty);
#   /cache: clones, cargo and build trees, kept between builds; /out: AppDir and the AppImage.
set -euo pipefail
export CARGO_HOME=/cache/cargo CARGO_TARGET_DIR=/cache/target XDG_CACHE_HOME=/cache HOME=/cache/home
mkdir -p "$HOME"
app=/out/AppDir share=/out/AppDir/usr/share/winapps-wrapper
rm -rf "$app"
mkdir -p "$app/usr/bin" "$share/bin" "$share/lib" "$share/shareframe"

echo "== WinApps Wrapper (GUI)"
RUSTFLAGS="-C link-arg=-Wl,--wrap=hypot -C link-arg=-Wl,--wrap=hypotf" \
    cargo build --release --locked --manifest-path /src/wrapper/Cargo.toml
cp "$CARGO_TARGET_DIR/release/winapps-gui" "$app/usr/bin/"

echo "== Looking Glass client"
# the submodule shareframe/looking-glass (LGVER: its tag, from build.sh), copied without .git and patched. The copy is
# a git repository only while patching, so "git apply" follows its .gitattributes (the Windows project files are
# CRLF); without .git Looking Glass' CMake skips its submodule checks and takes its version from VERSION ("+": patched).
lgver=$LGVER
lg=/cache/looking-glass-src
rm -rf "$lg" && mkdir -p "$lg"
tar -C /src/shareframe/looking-glass --exclude=.git -c . | tar -C "$lg" -x
git -C "$lg" init -q
for p in /src/shareframe/patches/looking-glass/0*.patch; do git -C "$lg" apply "$p"; done
rm -rf "$lg/.git"
echo "$lgver+" > "$lg/VERSION"
# not -march=native (the builder's CPU), no libbfd backtraces (its soname changes with every binutils), audio through
# PulseAudio (22.04's PipeWire headers are too old for the client; PipeWire desktops serve it via pipewire-pulse)
cmake -S "$lg/client" -B /cache/looking-glass-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DOPTIMIZE_FOR_NATIVE=OFF \
    -DENABLE_BACKTRACE=OFF -DENABLE_LIBDECOR=ON -DENABLE_PIPEWIRE=OFF -DENABLE_PULSEAUDIO=ON >/dev/null
cmake --build /cache/looking-glass-build
cp /cache/looking-glass-build/looking-glass-client "$share/bin/"
cp -R "$lg/module" "$share/shareframe/module"

echo "== xfreerdp"
# No FFmpeg (H.264 falls back to RemoteFX/planar: fine on the same machine), no Kerberos (local accounts use NTLM),
# winpr's own Unicode tables instead of ICU's 30 MB.
FREERDP_CMAKE_ARGS="-DWITH_FFMPEG=OFF -DWITH_SWSCALE=OFF -DWITH_DSP_FFMPEG=OFF -DWITH_KRB5=OFF -DWITH_UNICODE_BUILTIN=ON" \
    bash /src/shareframe/build-freerdp.sh /cache/freerdp
cp /cache/freerdp/bin/xfreerdp "$share/bin/"
find /cache/freerdp/lib* -maxdepth 2 -name '*.so.*' -exec cp -P {} "$share/lib/" \;

echo "== libraries"
# Taken from the host instead: glibc, the graphics stack (Mesa/NVIDIA), X11/Wayland, audio servers' client libraries
# (their plugins live at distribution-specific paths), D-Bus/systemd, font config and the base libraries every desktop
# has. Bundling those breaks more than it fixes. OpenSSL is bundled: its soname changes (Arch went from libssl.so.3 to
# .4), and FreeRDP checks the VM's self-signed certificate against its own store, not the system's CA certificates.
skip='^(ld-linux|libc|libm|libdl|libpthread|librt|libresolv|libutil|libgcc_s|libstdc\+\+|libGL|libEGL|libGLX|libGLdispatch|libOpenGL|libGLES|libdrm|libgbm|libvulkan|libwayland-|libX11|libxcb|libXau|libXdmcp|libasound|libpulse|libpipewire|libdbus|libsystemd|libudev|libfontconfig|libfreetype|libharfbuzz|libz|libexpat|libuuid|libselinux|libcap|libgcrypt|libgpg-error|liblzma|libzstd|liblz4|libbz2|libpcre|libffi|libglib|libgio|libgobject|libgmodule)[.-]'
while :; do
    new=0
    for f in "$share"/bin/* "$share"/lib/*; do
        while read -r lib; do
            base=$(basename "$lib")
            [[ $base =~ $skip ]] && continue
            [ -e "$share/lib/$base" ] && continue
            cp -L "$lib" "$share/lib/$base" && new=1
        done < <(LD_LIBRARY_PATH="$share/lib" ldd "$f" | awk '$2 == "=>" && $3 ~ /^\// {print $3}')
    done
    [ $new = 1 ] || break
done
for f in "$share"/bin/*; do patchelf --set-rpath '$ORIGIN/../lib' "$f"; done
for f in "$share"/lib/*; do [ -L "$f" ] || patchelf --set-rpath '$ORIGIN' "$f"; done
missing=$(for f in "$share"/bin/*; do ldd "$f" | grep 'not found' || true; done)
[ -z "$missing" ] || { echo "unresolved libraries: $missing" >&2; exit 1; }
newest=$(for f in "$app/usr/bin"/* "$share"/bin/* "$share"/lib/*; do objdump -T "$f" 2>/dev/null; done |
    grep -o 'GLIBC_2\.[0-9]*' | sort -t. -k2 -n -u | tail -1)
echo "needs glibc ${newest#GLIBC_} or newer"

echo "== scripts, vGPU release"
s=/src/shareframe
cp "$s/lookingglass.sh" "$s/lg-freerdp" "$s/kvmfr.sh" "$s/setup-vm.sh" "$s/README.md" "$share/shareframe/"
cp -R "$s/guest" "$share/shareframe/guest"
mkdir -p "$share/shareframe/tray" && cp "$s/tray/install.sh" "$s/tray/winapps-tray" "$share/shareframe/tray/"
[ -d "$s/tray/guest" ] && cp -R "$s/tray/guest" "$share/shareframe/tray/guest"
if [ -n "$(ls -A /vgpu)" ]; then cp -R /vgpu "$share/vgpu"; fi
if [ -n "$(ls -A /lg-idd)" ]; then cp -R /lg-idd "$share/lg-idd"; fi
if [ -n "$(ls -A /winapps)" ]; then cp -a /winapps "$share/winapps"; fi
waver=$(cat /winapps/.git/winapps-upstream 2>/dev/null || true)
iddver=$(iconv -f UTF-16LE -t UTF-8 "$share/lg-idd/LGIdd.inf" 2>/dev/null | sed -n 's/^DriverVer *= *[^,]*,\([0-9.]*\).*/\1/p' || true)  # (none: no driver build found)

vgpuver=$(ls "$share/vgpu" 2>/dev/null | sed -n 's/^shareframe-virtual-display-driver-\(.*\)-setup\.exe$/\1/p' || true)  # (none: built with --no-vgpu)
frdpver=$FREERDP_VERSION
guiver=$(sed -n 's/^version = "\(.*\)"/\1/p' /src/wrapper/Cargo.toml | head -1)
echo "$guiver $(date -u +%Y%m%d%H%M%S) looking-glass=$lgver freerdp=$frdpver vgpu=${vgpuver:-none} lg-idd=${iddver:-none} winapps=${waver:-none}" > "$share/VERSION"

echo "== licenses"
# The license texts of everything inside: the GUI, the projects built from source, the GUI's Rust crates and the
# libraries taken from Ubuntu (WinApps carries its own, in winapps/).
lic=$share/licenses
mkdir -p "$lic/rust" "$lic/libraries"
cp /src/wrapper/LICENSE "$lic/winapps-wrapper.txt"
cp "$lg/LICENSE" "$lic/looking-glass.txt"
cp /cache/winapps-shareframe/freerdp-src/LICENSE "$lic/freerdp.txt"
reg=$(echo "$CARGO_HOME"/registry/src/*/)
cargo tree --locked --manifest-path /src/wrapper/Cargo.toml -e normal --prefix none --format '{p}|{l}' |
    sed 's/ (.*)//; s/ v/-/' | sort -u | while IFS='|' read -r crate spdx; do
    [ -d "$reg$crate" ] || continue  # the GUI itself
    echo "$crate: $spdx" >> "$lic/rust/LIST.txt"
    for f in "$reg$crate"/{LICENSE,LICENCE,COPYING,NOTICE,COPYRIGHT}* "$reg$crate"/fonts/*.txt; do  # (egui's fonts: OFL, UFL, ...)
        if [ -f "$f" ]; then mkdir -p "$lic/rust/$crate" && cp "$f" "$lic/rust/$crate/"; fi
    done
done
# crates that publish no license file: the license texts their SPDX names refer to
cp /usr/share/common-licenses/Apache-2.0 "$lic/rust/Apache-2.0.txt"
for f in "$share"/lib/*; do
    base=$(basename "$f")
    [[ $base == libfreerdp* || $base == libwinpr* || $base == librdtk* || $base == libuwac* ]] && continue  # FreeRDP's
    pkg=$(dpkg -S "*/$base" 2>/dev/null | head -1 | cut -d: -f1 || true)  # (none for libdecor: built in /usr/local)
    if [ -n "$pkg" ] && [ -f "/usr/share/doc/$pkg/copyright" ]; then
        cp "/usr/share/doc/$pkg/copyright" "$lic/libraries/$pkg.txt"
    elif [[ $base == libdecor* ]]; then
        cp /usr/local/share/doc/libdecor/LICENSE "$lic/libraries/libdecor.txt"
    else
        echo "no license found for $base" >&2; exit 1
    fi
done
echo "$(find "$lic/rust" -mindepth 1 -maxdepth 1 -type d | wc -l) crates with license files, $(wc -l < "$lic/rust/LIST.txt") listed, $(ls "$lic/libraries" | wc -l) libraries"

echo "== AppImage"
cp /pkg/AppRun "$app/AppRun"
cp /src/wrapper/assets/winapps-gui.png "$app/winapps-gui.png"
cat > "$app/winapps-gui.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=WinApps Wrapper
Comment=WinApps and its Windows VMs
Exec=winapps-gui
Icon=winapps-gui
StartupWMClass=winapps-gui
Categories=System;
DESKTOP
tool=/cache/appimagetool-x86_64.AppImage
[ -x "$tool" ] || { curl -fsSL -o "$tool" \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage && chmod +x "$tool"; }
# (a new file, renamed over the old one: that works while the old AppImage is running)
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tool" -n "$app" /out/WinApps_Wrapper-x86_64.AppImage.new
mv -f /out/WinApps_Wrapper-x86_64.AppImage.new /out/WinApps_Wrapper-x86_64.AppImage
cat "$share/VERSION"
