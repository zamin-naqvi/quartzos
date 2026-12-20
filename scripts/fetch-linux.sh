#!/usr/bin/env bash
# Linux userland for QuartzOS's Linux compatibility layer (linux/ in the boot
# image), downloaded once into build/linux-cache from Ubuntu's archive:
#   - busybox-static (GPL-2.0): /bin tools and the shell
#   - libc6 (LGPL-2.1): the dynamic loader, libc and libm, so dynamically
#     linked Linux programs run
#   - ca-certificates (MPL-2.0): the Mozilla root certificates, used by
#     QuartzOS's own HTTPS and by Linux programs
#
# Usage: scripts/fetch-linux.sh <initrd dir>
# LINUX_TESTS=1 also builds small test programs into linux/bin.
set -euo pipefail
cd "${QUARTZ_REPO:-$(dirname "$0")/..}"
OUT="${1:?initrd dir}"
CACHE="build/linux-cache"
mkdir -p "$CACHE" "$OUT/linux/lib/x86_64-linux-gnu" "$OUT/linux/bin"

fetch() { # package -> extracted tree in $CACHE/<package>
    local pkg="$1"
    [ -d "$CACHE/$pkg" ] && return 0
    echo "[linux] downloading $pkg"
    local tmp
    tmp=$(mktemp -d)
    if ! ( cd "$tmp" && apt-get download "$pkg" >/dev/null 2>&1 ); then
        echo "[linux] could not download $pkg" >&2
        rm -rf "$tmp"
        return 1
    fi
    dpkg-deb -x "$tmp"/"$pkg"_*.deb "$CACHE/$pkg"
    rm -rf "$tmp"
}

if fetch busybox-static; then
    cp "$CACHE/busybox-static/usr/bin/busybox" "$OUT/linux/busybox"
    cp "$CACHE/busybox-static/usr/share/doc/busybox-static/copyright" "$OUT/linux/COPYING.busybox"
    "$OUT/linux/busybox" --list | sort > "$OUT/linux/applets"
    echo "[linux] busybox: $(wc -l < "$OUT/linux/applets") tools"
fi
if fetch libc6; then
    L="$CACHE/libc6/usr/lib/x86_64-linux-gnu"
    cp "$L/ld-linux-x86-64.so.2" "$OUT/linux/lib/ld-linux-x86-64.so.2"
    for f in libc.so.6 libm.so.6; do cp "$L/$f" "$OUT/linux/lib/x86_64-linux-gnu/$f"; done
    cp "$CACHE/libc6/usr/share/doc/libc6/copyright" "$OUT/linux/COPYING.glibc"
    echo "[linux] glibc: loader, libc, libm"
fi
if fetch ca-certificates; then
    mkdir -p "$OUT/linux/etc/ssl/certs"
    cat "$CACHE"/ca-certificates/usr/share/ca-certificates/mozilla/*.crt > "$OUT/linux/etc/ssl/certs/ca-certificates.crt"
    echo "[linux] root certificates: $(grep -c "BEGIN CERT" "$OUT/linux/etc/ssl/certs/ca-certificates.crt")"
fi
# Intel Wi-Fi firmware for the AX201 (Intel's redistributable licence), the
# file Linux's iwlwifi loads; QuartzOS's own Wi-Fi driver uses it.
FW=iwlwifi-QuZ-a0-hr-b0-77.ucode
FWURL=https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/intel/iwlwifi
if [ ! -s "$CACHE/$FW" ]; then
    echo "[linux] downloading Wi-Fi firmware $FW"
    curl -sfL -o "$CACHE/$FW" "$FWURL/$FW" || rm -f "$CACHE/$FW"
fi
if [ -s "$CACHE/$FW" ]; then
    mkdir -p "$OUT/linux/lib/firmware"
    cp "$CACHE/$FW" "$OUT/linux/lib/firmware/$FW"
    echo "[linux] Wi-Fi firmware: $FW"
fi
if [ "${LINUX_TESTS:-0}" = 1 ]; then
    cat > "$CACHE/hello.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <pthread.h>
static void *worker(void *arg) { *(int *)arg = 42; return 0; }
int main(int argc, char **argv) {
    char *p = malloc(100);
    strcpy(p, "dynamic glibc");
    pthread_t t; int v = 0;
    pthread_create(&t, 0, worker, &v);
    pthread_join(t, 0);
    printf("hello from a %s program, sqrt(2)=%.4f, thread said %d\n", p, sqrt(2.0), v);
    return 0;
}
EOF
    gcc -O2 -o "$OUT/linux/bin/hello-dyn" "$CACHE/hello.c" -lm -lpthread
    echo "[linux] test program linux/bin/hello-dyn"
fi
