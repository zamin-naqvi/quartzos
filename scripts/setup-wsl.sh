#!/usr/bin/env bash
# One-shot toolchain setup for a fresh Ubuntu 24.04 WSL: build tools, image
# tools, QEMU + OVMF, and Rust (the nightly in rust-toolchain.toml).
set -uo pipefail
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq build-essential nasm mtools dosfstools gdisk xorriso \
    qemu-system-x86 qemu-utils ovmf python3 curl git binutils >/tmp/apt.log 2>&1
echo "apt exit: $?"

if ! command -v rustup >/dev/null 2>&1 && [ ! -x "$HOME/.cargo/bin/rustup" ]; then
    curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none >/tmp/rustup.log 2>&1
    echo "rustup exit: $?"
fi
# shellcheck disable=SC1091
source "$HOME/.cargo/env"

cd "$(dirname "$0")/.."
rustup show active-toolchain 2>&1 | tail -2   # installs the pinned nightly

for t in nasm sgdisk mformat xorriso qemu-img qemu-system-x86_64 readelf cargo; do
    printf '%-20s %s\n' "$t" "$(command -v "$t" || echo MISSING)"
done
ls /usr/share/OVMF/
