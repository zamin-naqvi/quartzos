#!/usr/bin/env bash
# Compile the user programs and print errors (developer helper).
REPO=/mnt/c/Users/zaman/Documents/operating_system
cd "$REPO/user" || exit 1
source "$HOME/.cargo/env" 2>/dev/null || true
cargo build --release 2>&1 | tee /tmp/ucheck.log | grep -E '^error' -A14 | head -"${1:-200}"
echo "--- errors: $(grep -c '^error' /tmp/ucheck.log)  warnings: $(grep -c '^warning' /tmp/ucheck.log)"
tail -1 /tmp/ucheck.log
