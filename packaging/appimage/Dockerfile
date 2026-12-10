# Build environment for the WinApps Wrapper AppImage: Ubuntu 22.04 (glibc 2.35), so the binaries run on Debian 12,
# Ubuntu 22.04+, Fedora, RHEL 9+, Arch/CachyOS and the like.
FROM ubuntu:22.04
ARG DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential cmake ninja-build pkg-config git curl ca-certificates file patchelf unzip xz-utils \
      # Looking Glass client
      libegl-dev libgl-dev libgles-dev libfontconfig-dev libgmp-dev libspice-protocol-dev nettle-dev \
      libx11-dev libxcursor-dev libxi-dev libxinerama-dev libxpresent-dev libxss-dev libxkbcommon-dev \
      libwayland-dev wayland-protocols libpipewire-0.3-dev libpulse-dev libsamplerate0-dev meson libdbus-1-dev libcairo2-dev libpango1.0-dev \
      # FreeRDP
      libssl-dev libxext-dev libxdamage-dev libxv-dev libxkbfile-dev libxrandr-dev libxfixes-dev libxrender-dev \
      libasound2-dev libusb-1.0-0-dev libudev-dev libcjson-dev libfuse3-dev zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*
# libdecor 0.2 (Looking Glass needs >= 0.1.1; Ubuntu 22.04 has 0.1.0). Only the library is bundled: its window
# frames come from the host's own libdecor plugins (lookingglass.sh points LIBDECOR_PLUGIN_DIR at them).
RUN curl -fsSL https://gitlab.freedesktop.org/libdecor/libdecor/-/archive/0.2.2/libdecor-0.2.2.tar.gz | tar -xz -C /tmp \
    && meson setup /tmp/libdecor-build /tmp/libdecor-0.2.2 --prefix=/usr/local -Ddemo=false -Dgtk=disabled \
    && ninja -C /tmp/libdecor-build install && ldconfig \
    && install -Dm644 /tmp/libdecor-0.2.2/LICENSE /usr/local/share/doc/libdecor/LICENSE && rm -rf /tmp/libdecor-*
# Rust (the GUI's edition 2024 needs a newer one than Ubuntu ships), readable by the build's own user
ENV RUSTUP_HOME=/opt/rustup PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal --no-modify-path \
    && chmod -R a+rX /opt/rustup /opt/cargo
