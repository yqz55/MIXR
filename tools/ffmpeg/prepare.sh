#!/usr/bin/env bash
# Invoked by build.ps1 with MSYS2 bash. Keep all inputs and outputs in this
# checkout, even when run manually from a different working directory.
set -euo pipefail
export LC_ALL=C MSYSTEM=UCRT64
export PATH="/ucrt64/bin:/usr/bin:$PATH"
script=$(cygpath -u "$0")
root=$(cd "$(dirname "$script")/../.." && pwd -P)
mkdir -p "$root/.work/codecs"
cd "$root/.work/codecs"
export TEMP="$(cygpath -w "$PWD")" TMP="$(cygpath -w "$PWD")" TMPDIR=.
mkdir -p downloads host sdk/include sdk/lib/pkgconfig

archive() {
    local url=$1 hash=$2 folder=$3 name="downloads/${1##*/}"
    if [[ ! -f $name ]] || ! printf '%s  %s\n' "$hash" "$name" | sha256sum --check --status; then
        curl.exe --fail --silent --show-error --location --retry 2 --max-time 600 \
            --proto '=https' --proto-redir '=https' "$url" --output "$name.part"
        printf '%s  %s\n' "$hash" "$name.part" | sha256sum --check
        mv -f -- "$name.part" "$name"
    fi
    bsdtar -xf "$name" -C "$folder"
}

archive 'https://ffmpeg.org/releases/ffmpeg-9.0.3.tar.xz' \
    ca9648b3add91f598ae8fecdddc18d8e58adc210efff22fd14a3ed39664aa7da .
archive 'https://github.com/LizardByte/build-deps/releases/download/v2026.1207.15500/Windows-AMD64-ffmpeg-encode.tar.gz' \
    7f567ae3a8c380d0af0bb9a9d3c5ad2ec207452b8cd12a25c002e2d0bc9524d5 .
archive 'https://repo.msys2.org/msys/x86_64/make-4.4.1-3-x86_64.pkg.tar.zst' \
    af0bdba17f06fe037f0194069adaa31a8fe45f1a11381501896aea1fae37bd5d host
archive 'https://repo.msys2.org/msys/x86_64/diffutils-3.12-1-x86_64.pkg.tar.zst' \
    7902c8ce3d4dd69a0f5e98dc9d5c83c17b23314ba486169db57ef6e2835ce3b6 host
archive 'https://repo.msys2.org/mingw/ucrt64/mingw-w64-ucrt-x86_64-nasm-3.02-1-any.pkg.tar.zst' \
    e60cf678bedee3d6c9a9264f8dec5897520e5ff7e3ae80c2b90b2628c5f51d58 host

# Keep FFmpeg headers and libraries from the same source build. The fixed
# encode bundle contributes only the external libraries and SDK headers.
cp -R ffmpeg/include/{AMF,ffnvcodec,x264.h,x264_config.h,x265.h,x265_config.h} sdk/include/
cp ffmpeg/lib/{libx264.a,libx265.a,libvpl.a} sdk/lib/
cp -R /ucrt64/include/vpl sdk/include/
for file in ffmpeg/lib/pkgconfig/{x264,x265}.pc /ucrt64/lib/pkgconfig/vpl.pc; do
    sed 's|^prefix=.*|prefix=../sdk|' "$file" > "sdk/lib/pkgconfig/${file##*/}"
done
cat >sdk/lib/pkgconfig/ffnvcodec.pc <<'PC'
prefix=../sdk
Name: ffnvcodec
Version: 13.1.0.0
Description: NVIDIA Video Codec SDK headers
Cflags: -I${prefix}/include
PC

# In-tree configure and relative flag paths keep whitespace and parentheses
# in a checkout name out of Make's unquoted compiler arguments.
export PATH="$PWD/host/usr/bin:$PWD/host/ucrt64/bin:$PATH"
cd ffmpeg-9.0.3
export PKG_CONFIG_PATH=../sdk/lib/pkgconfig PKG_CONFIG_LIBDIR=../sdk/lib/pkgconfig
./configure --prefix=../sdk --target-os=mingw32 --arch=x86_64 \
    --disable-everything --disable-autodetect --disable-programs --disable-network \
    --disable-doc --disable-debug --disable-shared --enable-static --disable-avfilter \
    --disable-avformat --disable-avdevice --disable-swresample --enable-swscale --enable-gpl \
    --enable-libx264 --enable-libx265 --enable-libvpl --enable-ffnvcodec --enable-nvenc \
    --enable-amf --enable-d3d11va --enable-dxva2 \
    --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2 \
    --enable-encoder=libx264,libx265,h264_nvenc,hevc_nvenc,h264_qsv,hevc_qsv,h264_amf,hevc_amf \
    --enable-decoder=h264,hevc --enable-parser=h264,hevc \
    --extra-cflags=-I../sdk/include --extra-ldflags=-L../sdk/lib \
    --pkg-config-flags='--static --dont-define-prefix' \
    --extra-libs='-lstdc++ -lole32 -luuid -ladvapi32 -lgdi32'
make -j"${MIXR_JOBS:-8}" install-libs install-headers
