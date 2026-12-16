#!/usr/bin/env bash
# Show warnings from the last user build and the ELF layout of each program.
REPO=/mnt/c/Users/zaman/Documents/operating_system
cd "$REPO/user" || exit 1
source "$HOME/.cargo/env" 2>/dev/null || true
cargo build --release 2>&1 | grep -E '^warning' -A5 | head -30
B=target/x86_64-unknown-none/release
for p in shell hello selftest fault spin echod ping; do
    printf '%-9s %8s bytes  ' "$p" "$(stat -c %s $B/$p)"
    readelf -h $B/$p | awk '/Type:/{printf "%s ", $2} /Entry/{printf "entry %s  ", $4}'
    readelf -lW $B/$p | awk '/LOAD/{printf "[%s %s %s] ", $3, $6, $7}'
    echo
done
readelf -lW $B/hello | sed -n '/Program Headers/,/Section to Segment/p'
