#!/usr/bin/env bash
# Build the bootloader + kernel and assemble a bootable ESP directory.
set -euo pipefail

cd "${QUARTZ_REPO:-$(dirname "$0")/..}"
# shellcheck disable=SC1090
source "$HOME/.cargo/env" 2>/dev/null || true

PROFILE="${PROFILE:-release}"
CARGO_FLAGS=()
[ "$PROFILE" = "release" ] && CARGO_FLAGS+=(--release)

echo "[build] user programs (user/)"
( cd user && cargo build --release )
USER_BIN="user/target/x86_64-unknown-none/release"
USER_PROGRAMS=(shell hello selftest fault spin echod ping files settings notes calculator clock monitor calendar paint camera photos music installer store videos downloads chrome)

# Boot image: bin/<program> plus the files in rootfs/, as a POSIX ustar
# archive. The kernel embeds it (kernel/build.rs) and serves it read-only.
echo "[build] boot image build/initrd.tar"
rm -rf build/initrd && mkdir -p build/initrd/bin
for p in "${USER_PROGRAMS[@]}"; do
    cp "$USER_BIN/$p" "build/initrd/bin/$p"
    strip --strip-debug "build/initrd/bin/$p" 2>/dev/null || true
done
echo "[build] C/C++ SDK and programs (sdk/c)"
bash sdk/c/build.sh
for p in sdk/c/out/bin/*; do
    [ -f "$p" ] && cp "$p" "build/initrd/bin/$(basename "$p")"
done
cp -r rootfs/. build/initrd/
bash scripts/fetch-linux.sh build/initrd
( cd build/initrd && tar --format=ustar --owner=0 --group=0 --sort=name -cf ../initrd.tar . )
tar -tvf build/initrd.tar | awk '{print "        " $3 "\t" $6}'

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
# marks a live (installer) medium; an installed disk never has it
echo "QuartzOS live medium" > "$ESP/QUARTZOS.LIVE"

# Build a real GPT disk image with an EFI System Partition. OVMF boots this far
# more reliably than QEMU's VVFAT directory emulation.
IMG="build/disk.img"
echo "[build] building GPT disk image ${IMG}"
rm -f "$IMG"
dd if=/dev/zero of="$IMG" bs=1M count=160 status=none
sgdisk --clear --new=1:2048:0 --typecode=1:ef00 --change-name=1:"EFI System" "$IMG" >/dev/null
mformat -i "$IMG@@1M" -F ::
mmd -i "$IMG@@1M" ::/EFI ::/EFI/BOOT
mcopy -i "$IMG@@1M" "$ESP/EFI/BOOT/BOOTX64.EFI" ::/EFI/BOOT/
mcopy -i "$IMG@@1M" "$ESP/kernel.elf" ::/
mcopy -i "$IMG@@1M" "$ESP/QUARTZOS.LIVE" ::/

# Build a UEFI-bootable ISO (for VirtualBox / real optical media). The kernel is
# embedded in BOOTX64.EFI, so the ESP only needs the bootloader.
ISO="build/quartzos.iso"
ESP_IMG="build/esp.img"
echo "[build] building UEFI ISO ${ISO}"
rm -f "$ESP_IMG"
# 64 MiB so FAT32 (-F) is valid; OVMF/VirtualBox reject a too-small FAT32.
dd if=/dev/zero of="$ESP_IMG" bs=1M count=64 status=none
mformat -i "$ESP_IMG" -F ::
mmd -i "$ESP_IMG" ::/EFI ::/EFI/BOOT
mcopy -i "$ESP_IMG" "$BOOT_EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$ESP_IMG" "$ESP/QUARTZOS.LIVE" ::/
rm -rf build/iso && mkdir -p build/iso
cp "$ESP_IMG" build/iso/esp.img
# El Torito EFI entry + an actual EFI partition (GPT) built from the same image,
# plus a protective MBR. This dual exposure is what makes OVMF and VirtualBox
# reliably find and boot the ESP.
xorriso -as mkisofs -V QUARTZOS -J -R \
    --efi-boot esp.img \
    -efi-boot-part --efi-boot-image \
    --protective-msdos-label \
    -o "$ISO" build/iso >/dev/null 2>&1

# VirtualBox-native disk image, for attaching as a SATA hard disk.
VDI="build/quartzos.vdi"
echo "[build] building VirtualBox VDI ${VDI}"
rm -f "$VDI"
qemu-img convert -f raw -O vdi "$IMG" "$VDI" >/dev/null 2>&1

echo "[build] done:"
echo "        bootloader -> $ESP/EFI/BOOT/BOOTX64.EFI"
echo "        disk image -> $IMG"
echo "        iso        -> $ISO  (UEFI; enable EFI in VirtualBox)"
echo "        vdi        -> $VDI  (attach as SATA disk; enable EFI)"
