#!/usr/bin/env bash
# Build + boot under QEMU headless with a timeout, printing the serial output.
# Forces TCG so the serial log is captured reliably (KVM can lose the buffer on
# a forced stop).
set -uo pipefail
cd "$(dirname "$0")/.."
source "$HOME/.cargo/env" 2>/dev/null || true

KVM=0 TIMEOUT="${TIMEOUT:-25}" ./scripts/run.sh
