#!/usr/bin/env bash
# qemu-test.sh with USB=1: xHCI + USB keyboard, tablet and mouse.
#   qemu-usb-test.sh SECS '@scripts/keys-usb.txt'
REPO=${QUARTZ_REPO:-/mnt/c/Users/zaman/Documents/operating_system}
tr -d '\r' < "$REPO/scripts/qemu-test.sh" > /tmp/qemu-test-usb.sh
USB=1 exec bash /tmp/qemu-test-usb.sh "$@"
