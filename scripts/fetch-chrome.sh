#!/usr/bin/env bash
# Google Chrome (the official "Chrome for Testing" headless build) for
# QuartzOS's Linux layer, plus the Linux libraries and fonts it needs, packed
# as build/apps.tar. The bootloader loads \QUARTZOS\APPS.TAR from the boot
# volume and the kernel adds it to the boot file system (linux/...).
#
# Chrome is downloaded once into build/linux-cache/chrome. The libraries come
# from this (Ubuntu 24.04) build machine, the same release as the glibc that
# fetch-linux.sh ships.
set -euo pipefail
cd "${QUARTZ_REPO:-$(dirname "$0")/..}"
CACHE=build/linux-cache/chrome
STAGE=build/apps
mkdir -p "$CACHE"
if [ ! -x "$CACHE/chrome-headless-shell-linux64/chrome-headless-shell" ]; then
    url=$(curl -s https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json |
        python3 -c 'import json,sys; d=json.load(sys.stdin); print([x["url"] for x in d["channels"]["Stable"]["downloads"]["chrome-headless-shell"] if x["platform"]=="linux64"][0])')
    echo "[chrome] downloading $url"
    curl -sL -o "$CACHE/hs.zip" "$url"
    (cd "$CACHE" && unzip -qo hs.zip && rm hs.zip)
fi
B="$CACHE/chrome-headless-shell-linux64/chrome-headless-shell"
rm -rf "$STAGE"
mkdir -p "$STAGE/linux/opt/chrome" "$STAGE/linux/lib/x86_64-linux-gnu" "$STAGE/linux/share/fonts" "$STAGE/linux/etc"
cp -r "$CACHE/chrome-headless-shell-linux64/." "$STAGE/linux/opt/chrome/"
# every library Chrome loads, except glibc's own (fetch-linux.sh ships those)
ldd "$B" | awk '/=> \// {print $3}' | sort -u | while read -r lib; do
    case "$(basename "$lib")" in
        libc.so.6|libm.so.6|ld-linux-x86-64.so.2) continue ;;
    esac
    cp -L "$lib" "$STAGE/linux/lib/x86_64-linux-gnu/$(basename "$lib")"
done
# libraries Chrome opens later with dlopen
for extra in libnssckbi.so libsoftokn3.so libfreebl3.so libfreeblpriv3.so libnsssysinit.so; do
    f=$(ls /usr/lib/x86_64-linux-gnu/$extra /usr/lib/x86_64-linux-gnu/nss/$extra 2>/dev/null | head -1 || true)
    [ -n "$f" ] && cp -L "$f" "$STAGE/linux/lib/x86_64-linux-gnu/$extra"
done
for extra in libfontconfig.so.1 libfreetype.so.6 libpng16.so.16 libbrotlidec.so.1 libbrotlicommon.so.1 libdl.so.2 libpthread.so.0 librt.so.1; do
    f=/usr/lib/x86_64-linux-gnu/$extra
    [ -e "$f" ] && cp -L "$f" "$STAGE/linux/lib/x86_64-linux-gnu/$extra"
done
# fonts and the fontconfig setup
cp -rL /usr/share/fonts/truetype/dejavu "$STAGE/linux/share/fonts/"
mkdir -p "$STAGE/linux/etc/fonts"
cp -L /etc/fonts/fonts.conf "$STAGE/linux/etc/fonts/"
# a small test page
mkdir -p "$STAGE/linux/share/quartz"
cat > "$STAGE/linux/share/quartz/hello.html" <<'EOF'
<!doctype html><html><head><meta charset="utf-8"><title>QuartzOS</title>
<style>body{font-family:DejaVu Sans,sans-serif;margin:0;height:100vh;display:flex;align-items:center;justify-content:center;background:linear-gradient(135deg,#f6f3ee,#e7e1d8)}
.card{background:#fff;border-radius:24px;padding:48px 64px;box-shadow:0 10px 40px rgba(0,0,0,.12);text-align:center}
h1{margin:0 0 8px;font-size:44px;color:#222}p{margin:0;color:#666;font-size:20px}</style></head>
<body><div class="card"><h1>Hello from Chrome</h1><p>Google Chrome, running on QuartzOS through its Linux layer</p><p id="js"></p></div>
<script>document.getElementById('js').textContent='JavaScript works: 6 x 7 = '+(6*7)+', '+navigator.userAgent.split(' ').slice(-2).join(' ');</script></body></html>
EOF
# FFmpeg (static build, GPL) for Videos: every common video and audio format
FF="$CACHE/../ffmpeg"
if [ ! -x "$FF/ffmpeg" ]; then
    echo "[apps] downloading FFmpeg"
    mkdir -p "$FF"
    # BtbN's GPL build: links only glibc, which the Linux layer ships
    curl -sL -o "$FF/ff.tar.xz" https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz
    tar -xJf "$FF/ff.tar.xz" -C "$FF" --strip-components=1
    mv "$FF/bin/ffmpeg" "$FF/bin/ffprobe" "$FF/"
    [ -f "$FF/LICENSE.txt" ] && cp "$FF/LICENSE.txt" "$FF/GPLv3.txt"
    rm -rf "$FF/ff.tar.xz" "$FF/bin" "$FF/doc" "$FF/man" "$FF/include" "$FF/lib"
fi
mkdir -p "$STAGE/linux/bin" "$STAGE/linux/share/doc"
cp "$FF/ffmpeg" "$FF/ffprobe" "$STAGE/linux/bin/"
# the glibc pieces FFmpeg links besides libc and libm (libmvec, libresolv ...)
ldd "$FF/ffmpeg" | awk '/=> \// {print $3}' | while read -r lib; do
    case "$(basename "$lib")" in
        libc.so.6|libm.so.6|ld-linux-x86-64.so.2) continue ;;
    esac
    cp -L "$lib" "$STAGE/linux/lib/x86_64-linux-gnu/$(basename "$lib")"
done
[ -f "$FF/GPLv3.txt" ] && cp "$FF/GPLv3.txt" "$STAGE/linux/share/doc/ffmpeg-GPLv3.txt"
# a short test video (colour bars and a tone) for Videos and the test run
if [ ! -f "$FF/sample.mp4" ]; then
    "$FF/ffmpeg" -loglevel error -f lavfi -i testsrc2=duration=8:size=640x360:rate=30 -f lavfi -i sine=frequency=440:duration=8 \
        -c:v libx264 -pix_fmt yuv420p -c:a aac -shortest "$FF/sample.mp4"
fi
mkdir -p "$STAGE/linux/share/quartz"
cp "$FF/sample.mp4" "$STAGE/linux/share/quartz/sample.mp4"
cat > "$STAGE/linux/share/quartz/selftest.sh" <<'EOF'
echo SELFTEST-START
ffprobe -v quiet -show_entries format=duration -of default=nw=1 /usr/share/quartz/sample.mp4
ffmpeg -y -nostdin -loglevel error -i /usr/share/quartz/sample.mp4 -frames:v 1 -f rawvideo -pix_fmt gray /home/frame.raw
wc -c /home/frame.raw
echo SELFTEST-END
EOF
(cd "$STAGE" && tar --format=ustar --owner=0 --group=0 --sort=name -cf ../apps.tar .)
echo "[chrome] build/apps.tar: $(du -h build/apps.tar | cut -f1), $(ls "$STAGE/linux/lib/x86_64-linux-gnu" | wc -l) libraries"
