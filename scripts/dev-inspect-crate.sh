#!/usr/bin/env bash
# Developer helper: show a registry crate's features and grep its source.
# Usage: dev-inspect-crate.sh <crate-dir-glob> <grep-pattern>
f=$(ls -d "$HOME"/.cargo/registry/src/*/$1 2>/dev/null | head -1)
echo "crate: $f"
sed -n '/\[features\]/,/^\[/p' "$f/Cargo.toml"
grep -rn -- "$2" "$f/src" | head -40
