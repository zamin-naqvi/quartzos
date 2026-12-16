#!/usr/bin/env bash
# Resolve a kernel address to the containing symbol (release build).
#   addr2sym.sh 0xffffffff8000a4a6
REPO=${QUARTZ_REPO:-/mnt/c/Users/zaman/Documents/operating_system}
K="$REPO/target/x86_64-unknown-none/release/kernel"
A=$(printf '%016x' "$1")
nm -C --numeric-sort "$K" | awk -v a="$A" '$1 <= a { last = $0 } END { print last }'
addr2line -f -C -i -e "$K" "$1" 2>/dev/null | head -6
