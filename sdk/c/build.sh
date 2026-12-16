#!/usr/bin/env bash
# Build the QuartzOS C/C++ SDK (crt0 + libc + C++ runtime) and the example
# programs. Output: sdk/c/out/{lib/, bin/}.
#
#   sdk/c/build.sh            (called by scripts/build.sh)
#
# Compiling your own program:
#   clang $QCFLAGS -c app.c -o app.o
#   ld.lld $QLDFLAGS out/lib/crt0.o app.o out/lib/libquartz-c.a -o app
set -euo pipefail
SDK="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SDK/../.." && pwd)"
OUT="$SDK/out"
mkdir -p "$OUT/lib" "$OUT/obj" "$OUT/bin"

if ! command -v clang >/dev/null || ! command -v ld.lld >/dev/null; then
    echo "[c-sdk] clang/ld.lld not installed (scripts/setup-c-sdk.sh); skipping C/C++ programs"
    exit 0
fi

COMMON=(--target=x86_64-unknown-none-elf -ffreestanding -nostdlib -fno-pic -fno-pie
        -mno-red-zone -mcmodel=small -fno-stack-protector -O2 -Wall -Wextra
        -I"$SDK/include" -ffunction-sections -fdata-sections)
CFLAGS=("${COMMON[@]}" -std=c11)
CXXFLAGS=("${COMMON[@]}" -std=c++17 -fno-exceptions -fno-rtti -fno-threadsafe-statics)
LDFLAGS=(-static -nostdlib --no-pie -z noexecstack --gc-sections -T "$REPO/user/linker.ld")

clang "${COMMON[@]}" -c "$SDK/src/crt0.S" -o "$OUT/lib/crt0.o"
clang "${CFLAGS[@]}" -c "$SDK/src/qlibc.c" -o "$OUT/obj/qlibc.o"
clang "${CXXFLAGS[@]}" -c "$SDK/src/cxxrt.cpp" -o "$OUT/obj/cxxrt.o"
rm -f "$OUT/lib/libquartz-c.a"
llvm-ar rcs "$OUT/lib/libquartz-c.a" "$OUT/obj/qlibc.o" "$OUT/obj/cxxrt.o" 2>/dev/null \
    || ar rcs "$OUT/lib/libquartz-c.a" "$OUT/obj/qlibc.o" "$OUT/obj/cxxrt.o"

clang "${CFLAGS[@]}" -c "$SDK/examples/chello.c" -o "$OUT/obj/chello.o"
ld.lld "${LDFLAGS[@]}" "$OUT/lib/crt0.o" "$OUT/obj/chello.o" "$OUT/lib/libquartz-c.a" -o "$OUT/bin/chello"

clang "${CXXFLAGS[@]}" -c "$SDK/examples/cxxdemo.cpp" -o "$OUT/obj/cxxdemo.o"
ld.lld "${LDFLAGS[@]}" "$OUT/lib/crt0.o" "$OUT/obj/cxxdemo.o" "$OUT/lib/libquartz-c.a" -o "$OUT/bin/cxxdemo"

clang "${CFLAGS[@]}" -c "$SDK/examples/cthreads.c" -o "$OUT/obj/cthreads.o"
ld.lld "${LDFLAGS[@]}" "$OUT/lib/crt0.o" "$OUT/obj/cthreads.o" "$OUT/lib/libquartz-c.a" -o "$OUT/bin/cthreads"
echo "[c-sdk] built $(ls "$OUT/bin" | tr '\n' ' ')"
