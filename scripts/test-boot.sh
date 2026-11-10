#!/usr/bin/env bash
# Build + boot under QEMU headless with a timeout, printing the serial output.
# Used to verify a boot from the command line / CI.
set -uo pipefail
cd "$(dirname "$0")/.."
source "$HOME/.cargo/env" 2>/dev/null || true

TIMEOUT="${TIMEOUT:-25}" ./scripts/run.sh
