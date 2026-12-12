#!/bin/sh
# build pacmon-armhf: cross-compiled release binary for pyra (armv7)
# lives in armhf-x/; output goes to the project root
# needs: arm-linux-gnueabihf-gcc, libpcap-dev:armhf, libncurses-dev:armhf,
# qemu-user-static (ncurses build script runs an armhf helper)
set -eu

cd "$(dirname "$0")/.." # project root

command -v cargo >/dev/null || { echo "cargo not found; install rustup" >&2; exit 1; }
command -v arm-linux-gnueabihf-gcc >/dev/null || { echo "arm-linux-gnueabihf-gcc not found" >&2; exit 1; }

target=armv7-unknown-linux-gnueabihf
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH=/usr/lib/arm-linux-gnueabihf/pkgconfig
# libs bundled by armhf-x/appimage.sh load from ../lib next to the binary
export RUSTFLAGS="-C link-arg=-Wl,-rpath,\$ORIGIN/../lib"

cargo build --release --target "$target"

bin=${CARGO_TARGET_DIR:-target}/$target/release/pacmon
cp "$bin" ./pacmon-armhf
file ./pacmon-armhf
echo "built ./pacmon-armhf"
