# Build and test environment for Pluto on Linux. Ubuntu 24.04 is the oldest
# release we support, so a binary built here also runs on newer ones.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl pkg-config dpkg-dev \
    libgtk-4-dev libwebkitgtk-6.0-dev \
    bubblewrap xdg-dbus-proxy dbus-x11 fonts-dejavu-core adwaita-icon-theme \
    gstreamer1.0-plugins-good \
    xvfb xdotool openbox imagemagick python3 x11-utils \
 && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rust CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal -c clippy -c rustfmt \
 && chmod -R a+rwX /opt/rust /opt/cargo
# For the tests: a keyring, and finding buttons by name as a screen reader does.
RUN apt-get update && apt-get install -y --no-install-recommends \
    gnome-keyring at-spi2-core python3-gi gir1.2-atspi-2.0 \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
