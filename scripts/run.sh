#!/usr/bin/env bash
# Build everything, then boot it under QEMU with OVMF (UEFI firmware).
#
# Env vars:
#   KVM=1       enable KVM acceleration (default: off / TCG, most portable)
#   DISPLAY_ON=1 show the QEMU graphical window (default: headless, serial only)
#   TIMEOUT=30  seconds before QEMU is killed (0 = run until it exits)
set -euo pipefail

cd "$(dirname "$0")/.."
source "$HOME/.cargo/env" 2>/dev/null || true

./scripts/build.sh

# Locate OVMF firmware (split CODE/VARS preferred, combined as fallback).
OVMF_CODE=""
OVMF_VARS_SRC=""
for c in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd \
         /usr/share/edk2/x64/OVMF_CODE.4m.fd; do
    [ -f "$c" ] && OVMF_CODE="$c" && break
done
for v in /usr/share/OVMF/OVMF_VARS_4M.fd /usr/share/OVMF/OVMF_VARS.fd \
         /usr/share/edk2/x64/OVMF_VARS.4m.fd; do
    [ -f "$v" ] && OVMF_VARS_SRC="$v" && break
done

QEMU=(qemu-system-x86_64 -machine q35 -m 512M -smp 4)

if [ -n "$OVMF_CODE" ] && [ -n "$OVMF_VARS_SRC" ]; then
    mkdir -p build
    cp -f "$OVMF_VARS_SRC" build/OVMF_VARS.fd
    QEMU+=(-drive "if=pflash,format=raw,unit=0,file=${OVMF_CODE},readonly=on")
    QEMU+=(-drive "if=pflash,format=raw,unit=1,file=build/OVMF_VARS.fd")
elif [ -f /usr/share/ovmf/OVMF.fd ]; then
    QEMU+=(-bios /usr/share/ovmf/OVMF.fd)
else
    echo "error: OVMF firmware not found (install the 'ovmf' package)" >&2
    exit 1
fi

# Boot our GPT disk image via an AHCI controller (reliably bootable by OVMF).
QEMU+=(-device ahci,id=ahci)
QEMU+=(-drive "if=none,id=disk,format=raw,file=build/disk.img")
QEMU+=(-device ide-hd,drive=disk,bus=ahci.0,bootindex=0)
QEMU+=(-no-reboot)

# Auto-enable KVM when the device is usable (much faster); KVM=0 forces TCG.
KVM="${KVM:-auto}"
if [ "$KVM" = "auto" ]; then
    if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then KVM=1; else KVM=0; fi
fi
[ "$KVM" = "1" ] && QEMU+=(-enable-kvm -cpu host)
if [ "${DISPLAY_ON:-0}" = "1" ]; then
    QEMU+=(-vga std)
else
    QEMU+=(-display none -vga std)
fi

TIMEOUT="${TIMEOUT:-30}"
mkdir -p build

if [ "$TIMEOUT" = "0" ]; then
    # Interactive: serial live on the terminal, run until the guest exits.
    QEMU+=(-serial mon:stdio)
    echo "[run] ${QEMU[*]}"
    exec "${QEMU[@]}"
else
    # Automated: serial to a file (reliable under redirection), then print it.
    QEMU+=(-serial "file:build/serial.log")
    rm -f build/serial.log
    echo "[run] ${QEMU[*]}"
    # SIGTERM (default) lets QEMU flush the -serial file; SIGKILL after a grace.
    timeout --kill-after=5 "$TIMEOUT" "${QEMU[@]}" || true
    echo "----- serial.log -----"
    tr -d '\r' <build/serial.log 2>/dev/null || true
fi
