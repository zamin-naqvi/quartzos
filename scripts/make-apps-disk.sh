#!/usr/bin/env bash
# A bigger boot image for QEMU with \QUARTZOS\APPS.TAR (Chrome) on it:
# build/disk-apps.img (GPT, one FAT32 EFI system partition).
set -euo pipefail
cd "${QUARTZ_REPO:-$(dirname "$0")/..}"
IMG=build/disk-apps.img
SIZE=$(( $(stat -c %s build/apps.tar) / 1048576 + 128 ))
rm -f "$IMG"
dd if=/dev/zero of="$IMG" bs=1M count="$SIZE" status=none
sgdisk --clear --new=1:2048:0 --typecode=1:ef00 --change-name=1:"EFI System" "$IMG" >/dev/null
mformat -i "$IMG@@1M" -F ::
mmd -i "$IMG@@1M" ::/EFI ::/EFI/BOOT ::/QUARTZOS
mcopy -i "$IMG@@1M" build/esp/EFI/BOOT/BOOTX64.EFI ::/EFI/BOOT/
mcopy -i "$IMG@@1M" build/esp/kernel.elf build/esp/QUARTZOS.LIVE ::/
mcopy -i "$IMG@@1M" build/apps.tar ::/QUARTZOS/APPS.TAR
echo "[apps] $IMG (${SIZE} MiB)"
