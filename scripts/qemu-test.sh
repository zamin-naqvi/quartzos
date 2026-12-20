#!/usr/bin/env bash
# Boot build/disk.img headless in QEMU, optionally type into the desktop
# terminal, and save the serial log + a screenshot.
#
#   qemu-test.sh [seconds] [keys...]
#
# Each key argument is typed after the desktop is up: plain text is typed
# character by character, "{enter}" presses Enter, "{wait:N}" sleeps N
# seconds, "{ctrl-c}" sends Ctrl-C. The first Enter also unlocks the lock
# screen. Outputs: build/serial.log, build/qemu-shot.png.
set -u
REPO=${QUARTZ_REPO:-/mnt/c/Users/zaman/Documents/operating_system}
cd "$REPO" || exit 1
SECS=${1:-40}
shift || true

CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
cp -f /usr/share/OVMF/OVMF_VARS_4M.fd /tmp/qtest_vars.fd
SOCK=/tmp/qtest.$$.sock
rm -f build/serial.log build/qemu-shot.png
# Data disk for home/ (persists between runs). HOME_IMG=none to boot without.
HOME_IMG=${HOME_IMG:-build/home.img}
HOME_ARGS=()
if [ "$HOME_IMG" != none ]; then
  [ -f "$HOME_IMG" ] || truncate -s 64M "$HOME_IMG"
  HOME_ARGS=(-drive "if=none,id=home,format=raw,file=$HOME_IMG" -device ide-hd,drive=home,bus=ahci.1)
fi
# USB=1 adds an xHCI controller with a USB keyboard, tablet and mouse.
# The machine then has no PS/2 controller (i8042=off), like a PC without
# PS/2: all keyboard and pointer input reaches the guest over USB.
USB_ARGS=()
MACHINE=q35
if [ "${USB:-0}" = 1 ]; then
  MACHINE=q35,i8042=off
  # the keyboard sits behind a hub, to exercise hub support
  USB_ARGS=(-device qemu-xhci,id=xhci -device usb-hub,bus=xhci.0,port=1 -device usb-kbd,bus=xhci.0,port=1.1,id=ukbd
            -device usb-tablet,bus=xhci.0,id=utab -device usb-mouse,bus=xhci.0,id=umouse)
fi
# STICK=file adds a USB stick (mass storage) on its own xHCI controller.
if [ -n "${STICK:-}" ]; then
  USB_ARGS+=(-device qemu-xhci,id=xhcis -drive "if=none,id=stick,format=raw,file=$STICK" -device usb-storage,bus=xhcis.0,drive=stick)
fi
# NVME=file adds an NVMe SSD (an install target).
if [ -n "${NVME:-}" ]; then
  USB_ARGS+=(-drive "if=none,id=nv,format=raw,file=$NVME" -device nvme,serial=qtest,drive=nv)
fi
# NET=1: an e1000 card on QEMU's user network (DHCP, DNS, the internet
# through the host). USBNET=1: a USB network adapter (RNDIS/CDC) instead.
if [ "${NET:-0}" = 1 ]; then
  USB_ARGS+=(-netdev user,id=n0 -device e1000,netdev=n0)
fi
if [ "${USBNET:-0}" = 1 ]; then
  USB_ARGS+=(-device qemu-xhci,id=xhcin -netdev user,id=n1 -device usb-net,bus=xhcin.0,netdev=n1)
fi
ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm"

qemu-system-x86_64 -machine $MACHINE $ACCEL -cpu max -m ${MEM:-1024M} -smp 4 \
  -drive if=pflash,format=raw,unit=0,file=$CODE,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/qtest_vars.fd \
  -device ahci,id=ahci \
  -drive if=none,id=disk,format=raw,file=${BOOTDISK:-build/disk.img} \
  -device ide-hd,drive=disk,bus=ahci.0,bootindex=0 \
  "${HOME_ARGS[@]}" "${USB_ARGS[@]}" \
  -audiodev none,id=snd -device intel-hda -device hda-duplex,audiodev=snd \
  -serial file:build/serial.log -display none -vga std \
  -qmp "unix:${SOCK},server,nowait" &
QPID=$!

python3 - "$SOCK" "$SECS" "$@" <<'EOF'
import json, socket, sys, time
sock, secs, keys = sys.argv[1], float(sys.argv[2]), sys.argv[3:]
# "@path" reads one key item per line from a file (avoids shell quoting).
expanded = []
for k in keys:
    if k.startswith("@"):
        expanded += [l.rstrip("\r\n") for l in open(k[1:], encoding="utf-8") if l.rstrip("\r\n")]
    else:
        expanded.append(k)
keys = expanded
start = time.time()
s = socket.socket(socket.AF_UNIX)
for _ in range(200):
    try:
        s.connect(sock); break
    except OSError:
        time.sleep(0.1)
f = s.makefile('rw')
def cmd(o):
    s.sendall((json.dumps(o) + "\n").encode())
    while True:
        m = json.loads(f.readline())
        if 'error' in m:
            print('qmp error:', o.get('execute'), m['error'], file=sys.stderr)
            return m
        if 'return' in m:
            return m
f.readline(); cmd({"execute": "qmp_capabilities"})

def serial():
    try:
        return open("build/serial.log", errors="replace").read()
    except OSError:
        return ""
# wait for the desktop
while time.time() - start < secs and "starting desktop" not in serial():
    time.sleep(0.5)
time.sleep(4)

QC = {' ': 'spc', '-': 'minus', '=': 'equal', '.': 'dot', ',': 'comma', '/': 'slash',
      ';': 'semicolon', "'": 'apostrophe', '[': 'bracket_left', ']': 'bracket_right',
      '\\': 'backslash', '`': 'grave_accent'}
SHIFTED = {'!': '1', '@': '2', '#': '3', '$': '4', '%': '5', '^': '6', '&': '7', '*': '8',
           '(': '9', ')': '0', '_': 'minus', '+': 'equal', '"': 'apostrophe', ':': 'semicolon',
           '<': 'comma', '>': 'dot', '?': 'slash', '|': 'backslash', '~': 'grave_accent'}
def key(codes):
    # Release each key before the next press; QEMU's default hold time is
    # 100 ms, so back-to-back identical keys would otherwise overlap.
    cmd({"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": c} for c in codes], "hold-time": 25}})
    time.sleep(0.07)
def typ(text):
    for ch in text:
        if ch.isalpha():
            key(['shift', ch.lower()] if ch.isupper() else [ch])
        elif ch.isdigit():
            key([ch])
        elif ch in SHIFTED:
            key(['shift', SHIFTED[ch]])
        elif ch in QC:
            key([QC[ch]])
def usb_keys(codes):
    # press in order, release in reverse, on the USB keyboard only
    evs = lambda down: [{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": c}}} for c in codes]
    cmd({"execute": "input-send-event", "arguments": {"events": evs(True)}})
    time.sleep(0.03)
    cmd({"execute": "input-send-event", "arguments": {"events": list(reversed(evs(False)))}})
    time.sleep(0.06)
def usb_type(text):
    for ch in text:
        if ch.isalpha():
            usb_keys(['shift', ch.lower()] if ch.isupper() else [ch])
        elif ch.isdigit():
            usb_keys([ch])
        elif ch in SHIFTED:
            usb_keys(['shift', SHIFTED[ch]])
        elif ch in QC:
            usb_keys([QC[ch]])
def usb_btn(dev, down):
    cmd({"execute": "input-send-event", "arguments": {"events": [
        {"type": "btn", "data": {"button": "left", "down": down}}]}})
    time.sleep(0.08)
cur = [640, 400]  # the kernel centers the pointer at boot
def move_to(tx, ty):
    while abs(cur[0] - tx) > 1 or abs(cur[1] - ty) > 1:
        dx = max(-30, min(30, tx - cur[0]))
        dy = max(-30, min(30, ty - cur[1]))
        cmd({"execute": "input-send-event", "arguments": {"events": [
            {"type": "rel", "data": {"axis": "x", "value": dx}},
            {"type": "rel", "data": {"axis": "y", "value": dy}}]}})
        cur[0] += dx; cur[1] += dy
        time.sleep(0.02)
def click():
    for down in (True, False):
        cmd({"execute": "input-send-event", "arguments": {"events": [
            {"type": "btn", "data": {"button": "left", "down": down}}]}})
        time.sleep(0.1)
for k in keys:
    if k.startswith("{usb-type:"):
        usb_type(k[10:-1])
    elif k == "{usb-enter}":
        usb_keys(['ret'])
    elif k == "{regs}":
        r = cmd({"execute": "human-monitor-command", "arguments": {"command-line": "info registers -a"}})
        import re as _re
        print('regs:', ' '.join(_re.findall(r'RIP=[0-9a-f]+|CPU#\d+|HLT=\d', r.get('return', ''))), file=sys.stderr)
    elif k.startswith("{usb-click:"):
        # absolute tablet: QEMU's range is 0..0x7fff over the screen
        x, y = [int(v) for v in k[11:-1].split(",")]
        cmd({"execute": "input-send-event", "arguments": {"events": [
            {"type": "abs", "data": {"axis": "x", "value": x * 0x7fff // 1279}},
            {"type": "abs", "data": {"axis": "y", "value": y * 0x7fff // 799}}]}})
        time.sleep(0.15)
        usb_btn("utab", True); usb_btn("utab", False)
    elif k.startswith("{usb-move:"):
        dx, dy = [int(v) for v in k[10:-1].split(",")]
        cmd({"execute": "input-send-event", "arguments": {"events": [
            {"type": "rel", "data": {"axis": "x", "value": dx}},
            {"type": "rel", "data": {"axis": "y", "value": dy}}]}})
        time.sleep(0.1)
    elif k.startswith("{click:"):
        x, y = [int(v) for v in k[7:-1].split(",")]
        move_to(x, y); click()
    elif k.startswith("{rclick:"):
        x, y = [int(v) for v in k[8:-1].split(",")]
        move_to(x, y)
        for down in (True, False):
            cmd({"execute": "input-send-event", "arguments": {"events": [
                {"type": "btn", "data": {"button": "right", "down": down}}]}})
            time.sleep(0.1)
    elif k.startswith("{move:"):
        x, y = [int(v) for v in k[6:-1].split(",")]
        move_to(x, y)
    elif k in ("{wheel-down}", "{wheel-up}"):
        b = "wheel-down" if k == "{wheel-down}" else "wheel-up"
        for down in (True, False):
            cmd({"execute": "input-send-event", "arguments": {"events": [
                {"type": "btn", "data": {"button": b, "down": down}}]}})
            time.sleep(0.05)
    elif k.startswith("{shot:"):
        cmd({"execute": "screendump", "arguments": {"filename": "build/" + k[6:-1] + ".png", "format": "png"}})
        time.sleep(0.5)
    elif k.startswith("{key:"):
        key([k[5:-1]])
    elif k == "{enter}":
        key(['ret'])
    elif k == "{ctrl-c}":
        key(['ctrl', 'c'])
    elif k.startswith("{wait:"):
        time.sleep(float(k[6:-1]))
    else:
        typ(k)
while time.time() - start < secs:
    time.sleep(0.5)
cmd({"execute": "screendump", "arguments": {"filename": "build/qemu-shot.png", "format": "png"}})
time.sleep(1)
EOF

kill -TERM $QPID 2>/dev/null
wait $QPID 2>/dev/null
rm -f "$SOCK"
echo "--- serial log ($(wc -l < build/serial.log) lines) ---"
