#!/usr/bin/env bash
# Install the C/C++ toolchain used by sdk/c (clang + lld, freestanding).
export DEBIAN_FRONTEND=noninteractive
command -v clang >/dev/null && command -v ld.lld >/dev/null || {
    apt-get update -qq
    apt-get install -y -qq clang lld >/tmp/apt-clang.log 2>&1
    echo "apt exit: $?"
}
clang --version | head -1
ld.lld --version | head -1
