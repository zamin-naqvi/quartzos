#!/usr/bin/env python3
"""Connect to a QEMU QMP unix socket and save a PNG screenshot.

Usage: qmp_screendump.py <qmp.sock> <output.png>
"""
import json
import socket
import sys
import time


def main() -> int:
    sock_path, out = sys.argv[1], sys.argv[2]
    s = socket.socket(socket.AF_UNIX)
    for _ in range(50):
        try:
            s.connect(sock_path)
            break
        except OSError:
            time.sleep(0.2)
    else:
        print("could not connect to QMP socket", file=sys.stderr)
        return 1

    f = s.makefile("rw")

    def cmd(obj):
        s.sendall((json.dumps(obj) + "\n").encode())
        while True:
            line = f.readline()
            if not line:
                return None
            msg = json.loads(line)
            if "return" in msg or "error" in msg:
                return msg

    fmt = sys.argv[3] if len(sys.argv) > 3 else "png"
    f.readline()  # QMP greeting
    cmd({"execute": "qmp_capabilities"})
    r = cmd({"execute": "screendump",
             "arguments": {"filename": out, "format": fmt}})
    print("screendump:", r)
    return 0


if __name__ == "__main__":
    sys.exit(main())
