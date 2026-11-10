#!/usr/bin/env bash
# Build the bootloader + kernel and assemble a bootable ESP directory.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck disable=SC1090
source "$HOME/.cargo/env" 2>/dev/null || true

PROFILE="${PROFILE:-release}"
CARGO_FLAGS=()
[ "$PROFILE" = "release" ] && CARGO_FLAGS+=(--release)

echo "[build] kernel (x86_64-unknown-none)"
( cd kernel && cargo build "${CARGO_FLAGS[@]}" )

echo "[build] bootloader (x86_64-unknown-uefi)"
( cd boot && cargo build "${CARGO_FLAGS[@]}" )

KERNEL_BIN="target/x86_64-unknown-none/${PROFILE}/kernel"
BOOT_EFI="target/x86_64-unknown-uefi/${PROFILE}/boot.efi"

echo "[build] kernel ELF type:"
readelf -h "$KERNEL_BIN" | grep -E 'Type|Entry'

ESP="build/esp"
echo "[build] assembling ESP at ${ESP}"
rm -rf "$ESP"
mkdir -p "$ESP/EFI/BOOT"
cp "$BOOT_EFI" "$ESP/EFI/BOOT/BOOTX64.EFI"
cp "$KERNEL_BIN" "$ESP/kernel.elf"

# Build a real GPT disk image with an EFI System Partition. OVMF boots this far
# more reliably than QEMU's VVFAT directory emulation.
IMG="build/disk.img"
echo "[build] building GPT disk image ${IMG}"
rm -f "$IMG"
dd if=/dev/zero of="$IMG" bs=1M count=64 status=none
sgdisk --clear --new=1:2048:0 --typecode=1:ef00 --change-name=1:"EFI System" "$IMG" >/dev/null
mformat -i "$IMG@@1M" -F ::
mmd -i "$IMG@@1M" ::/EFI ::/EFI/BOOT
mcopy -i "$IMG@@1M" "$ESP/EFI/BOOT/BOOTX64.EFI" ::/EFI/BOOT/
mcopy -i "$IMG@@1M" "$ESP/kernel.elf" ::/

echo "[build] done:"
echo "        bootloader -> $ESP/EFI/BOOT/BOOTX64.EFI"
echo "        kernel     -> $ESP/kernel.elf"
echo "        disk image -> $IMG"
