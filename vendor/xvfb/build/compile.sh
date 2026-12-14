#!/bin/bash
# Called in the offline Alpine builder with fresh /work, /sources and /out.
set -euo pipefail
export LC_ALL=C TZ=UTC SOURCE_DATE_EPOCH=1794322146
export CFLAGS="-O2 -fno-strict-aliasing -ffunction-sections -fdata-sections -fstack-protector-strong"
export PKG_CONFIG_PATH=/work/prefix/lib/pkgconfig
export CPPFLAGS="-I/work/prefix/include"
export LDFLAGS="-L/work/prefix/lib"
jobs=${JOBS:-8}
cd /work
while read -r sha file url; do
    echo "$sha  /sources/$file" | sha256sum -c -
    tar xf "/sources/$file"
done < /recipe/sources.lock

library() (
    cd "$1"
    shift
    ./configure --quiet --prefix=/work/prefix --disable-shared --enable-static "$@"
    make -s -j"$jobs"
    make -s install
)
library libXau-*
library libfontenc-*
# Only the bundled bitmap fonts are needed. Avoid the network font server
# and external scalable font backends.
library libXfont2-* --disable-freetype --disable-fc --disable-devel-docs
meson setup xkbfile libxkbfile-* --prefix=/work/prefix --libdir=lib --default-library=static
meson install -C xkbfile

# Build the original ISO 10646 fonts and their legacy encodings.
mkdir -p data/fonts/misc
for source in font-misc-misc-* font-cursor-misc-*; do
    (cd "$source"; ./configure --quiet; make -s -j"$jobs")
    cp "$source"/*.pcf.gz data/fonts/misc/
done
cp font-alias-*/misc/fonts.alias data/fonts/misc/
mkfontdir data/fonts/misc
meson setup keyboards xkeyboard-config-* --prefix=/usr -Dnls=false -Dxorg-rules-symlinks=true
DESTDIR=/work/layouts meson install -C keyboards
cp -rL layouts/usr/share/xkeyboard-config-2 data/xkb

# Adapt the MIT-licensed unpins Linux xkbcomp source recipe for GNU ld.
# Localize the client-side XKB symbols so they cannot override server code.
packaging=/work/xvfb-21.1.24-1
(
    cd xkbcomp-*
    bison --defines=xkbparse.h -o xkbparse.c xkbparse.y
    cc -O2 "$packaging/tools/makekeys.c" -o makekeys
    ./makekeys /usr/include/X11/{keysymdef,XF86keysym,Sunkeysym,DECkeysym,HPkeysym}.h > ks_tables.h
    cc $CFLAGS $CPPFLAGS -I. -Dmain=unpin_xkbcomp_main \
        '-DDFLT_XKB_CONFIG_ROOT="/vtcode/xkb"' '-DPACKAGE_VERSION="1.5.0"' \
        -DHAVE_ASPRINTF=1 -DHAVE_REALLOCARRAY=1 -c \
        {action,alias,compat,expr,geometry,indicators,keycodes,keymap,keytypes,listing,misc,parseutils,symbols,utils,vmod,xkbcomp,xkbparse,xkbpath,xkbscan}.c \
        "$packaging"/src/{unpin_keysym,unpin_xkbcompute}.c
    cc $CFLAGS -c "$packaging/src/xkbcomp_stubs.c"
    cc $CFLAGS $CPPFLAGS -DHAVE_REALLOCARRAY=1 -I../libX11-1.8.14/include/X11 -I../libX11-1.8.14/src \
        -c ../libX11-*/src/xkb/{XKBAlloc,XKBMAlloc,XKBGAlloc,XKBMisc}.c
    ld -r -o /work/compiler.o *.o ../prefix/lib/libxkbfile.a
    objcopy --keep-global-symbol=unpin_xkbcomp_main /work/compiler.o
)

python3 /recipe/assets.py
cc -c assets.S
cc $CFLAGS -Wall -Wextra -Werror -I. -c /recipe/assets.c -o files.o

# Build the server with only the virtual framebuffer backend.
# The server supplies its own XKB symbols. Do not pull in client-side X11.
sed -i '/^Requires.private: x11/d' prefix/lib/pkgconfig/xkbfile.pc
(
    cd xorg-server-*
    python3 "$packaging/patch-ddxload.py"
    flags="'-static-pie', '-Wl,--gc-sections,-z,noexecstack,-z,relro,-z,now', '-Wl,--wrap=fopen,--wrap=open,--wrap=stat'"
    sed -i "/^    install: true,/i\\    link_args: [$flags, '/work/compiler.o', '/work/files.o', '/work/assets.o']," hw/vfb/meson.build
)
meson setup server xorg-server-* --wrap-mode=nodownload --buildtype=release \
    --default-library=static -Dprefer_static=true -Dxorg=false -Dxephyr=false \
    -Dxnest=false -Dxvfb=true -Dglamor=false -Ddri3=false -Dglx=false \
    -Dsecure-rpc=false -Dxdmcp=false -Ddocs=false -Dsha1=libmd \
    -Dudev=false -Dudev_kms=false -Ddrm=false -Dpciaccess=false \
    -Dxkb_dir=/vtcode/xkb -Dxkb_bin_dir=/usr/bin -Dxkb_output_dir=/tmp \
    -Ddefault_font_path=/vtcode/fonts/misc
ninja -C server -j"$jobs" hw/vfb/Xvfb

server=server/hw/vfb/Xvfb
strip --strip-all "$server"
if readelf -lW "$server" | grep 'INTERP' || readelf -d "$server" | grep -E 'NEEDED|TEXTREL' ||
    ! readelf -d "$server" | grep 'FLAGS_1.*PIE'; then
    echo "Xvfb must be a static position-independent executable" >&2
    exit 1
fi

# Fail before packaging if the embedded keyboard or default font is missing.
# -displayfd reports readiness only after the server has initialized.
"$server" -displayfd 3 -nolisten tcp -screen 0 3840x2160x24 -terminate \
    -extension MIT-SCREEN-SAVER 3>/work/display &
pid=$!
for _ in {1..100}; do
    [[ -s /work/display ]] && break
    kill -0 "$pid" || break
    sleep 0.05
done
[[ -s /work/display ]] || { echo "Xvfb failed to start" >&2; exit 1; }
kill "$pid"
wait "$pid"

artifact=/out/xvfb-21.1.26-x86_64-linux.zst
zstd -19 -T1 -f "$server" -o "$artifact"
sha256sum "$artifact"
