#!/usr/bin/env bash
# Compile only the kernel and print errors (developer helper).
# Usage: check-kernel.sh [max-lines]   (run from anywhere)
REPO=/mnt/c/Users/zaman/Documents/operating_system
[ -d "$REPO/kernel" ] || REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO/kernel" || exit 1
source "$HOME/.cargo/env" 2>/dev/null || true
cargo build --release 2>&1 | tee /tmp/kcheck.log | grep -E '^error' -A12 | head -"${1:-200}"
echo "--- errors: $(grep -c '^error' /tmp/kcheck.log)  warnings: $(grep -c '^warning' /tmp/kcheck.log)"
tail -1 /tmp/kcheck.log
