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
ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm"

qemu-system-x86_64 -machine q35 $ACCEL -cpu max -m 1024M -smp 4 \
  -drive if=pflash,format=raw,unit=0,file=$CODE,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/qtest_vars.fd \
  -device ahci,id=ahci \
  -drive if=none,id=disk,format=raw,file=build/disk.img \
  -device ide-hd,drive=disk,bus=ahci.0,bootindex=0 \
  "${HOME_ARGS[@]}" \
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
        if 'return' in m or 'error' in m:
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
    if k.startswith("{click:"):
        x, y = [int(v) for v in k[7:-1].split(",")]
        move_to(x, y); click()
    elif k in ("{wheel-down}", "{wheel-up}"):
        b = "wheel-down" if k == "{wheel-down}" else "wheel-up"
        for down in (True, False):
            cmd({"execute": "input-send-event", "arguments": {"events": [
                {"type": "btn", "data": {"button": b, "down": down}}]}})
            time.sleep(0.05)
    elif k.startswith("{shot:"):
        cmd({"execute": "screendump", "arguments": {"filename": "build/" + k[6:-1] + ".png", "format": "png"}})
        time.sleep(0.5)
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
