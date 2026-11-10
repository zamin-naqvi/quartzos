#!/usr/bin/env bash
# Build, boot headless, and capture a PNG screenshot of the framebuffer via QMP.
set -uo pipefail
cd "$(dirname "$0")/.."
source "$HOME/.cargo/env" 2>/dev/null || true

./scripts/build.sh >/dev/null 2>&1

CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
cp -f /usr/share/OVMF/OVMF_VARS_4M.fd build/OVMF_VARS.fd
rm -f build/screen.png build/serial.log
# Unix sockets are unsupported on the Windows-mounted fs; use Linux /tmp.
QMP_SOCK="$(mktemp -u /tmp/osqmp.XXXXXX.sock)"

# Force TCG (no KVM): headless QMP screendump only reflects guest VRAM writes
# reliably when QEMU traps them, which it does under TCG. KVM's dirty-tracking
# can leave the captured surface stale even though the pixels are in VRAM.
qemu-system-x86_64 -machine q35 -m 512M -smp 4 \
    -drive if=pflash,format=raw,unit=0,file="$CODE",readonly=on \
    -drive if=pflash,format=raw,unit=1,file=build/OVMF_VARS.fd \
    -device ahci,id=ahci \
    -drive if=none,id=disk,format=raw,file=build/disk.img \
    -device ide-hd,drive=disk,bus=ahci.0,bootindex=0 \
    -serial file:build/serial.log \
    -display none -vga std \
    -qmp "unix:${QMP_SOCK},server,nowait" &
QPID=$!

sleep 20
python3 scripts/qmp_screendump.py "$QMP_SOCK" "$(pwd)/build/screen.png" || true
sleep 1
kill -9 "$QPID" 2>/dev/null || true

echo "--- result ---"
ls -l build/screen.png 2>/dev/null && file build/screen.png 2>/dev/null
