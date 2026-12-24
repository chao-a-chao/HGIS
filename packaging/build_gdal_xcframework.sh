#!/usr/bin/env bash
# 构建内置 GDAL 静态库并打包为 HGISGDAL.xcframework（T0026）。
#
# GDAL 源码由 crates.io 的 gdal-src crate 提供（随 cargo 缓存/下载），经 gdal-sys bundled
# 特性在本地 CMake 静态编译，不依赖系统 GDAL。脚本随后把 libgdal.a 与头文件打包：
#   - 优先使用 xcodebuild -create-xcframework 生成 build/gdal/HGISGDAL.xcframework；
#   - 无 xcodebuild 或打包失败时退化为 build/gdal/{lib,include} 与 manifest.txt。
#
# 用法: ./packaging/build_gdal_xcframework.sh [debug|release]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
PROFILE="${1:-debug}"
export CMAKE_BUILD_PARALLEL_LEVEL="${CMAKE_BUILD_PARALLEL_LEVEL:-$(sysctl -n hw.ncpu 2>/dev/null || echo 4)}"

fail() {
  echo "build_gdal_xcframework FAILED: $*" >&2
  exit 1
}

echo "==> 1/4 编译 gdal 特性（内置静态 GDAL，${PROFILE}）"
if [ "$PROFILE" = "release" ]; then
  cargo build -p hgis-data --features gdal --release
else
  cargo build -p hgis-data --features gdal
fi

echo "==> 2/4 定位 libgdal.a 与头文件"
LIBGDAL="$(find "target/$PROFILE" -path '*gdal-src*/out*' -name 'libgdal.a' 2>/dev/null | head -1 || true)"
[ -n "$LIBGDAL" ] && [ -f "$LIBGDAL" ] || fail "找不到 libgdal.a（gdal-src 未以 bundled 构建？）"

SRC_DIR=""
for base in "$HOME/.cargo/registry/src" /tmp; do
  SRC_DIR="$(find "$base" -maxdepth 2 -type d -name 'gdal-src-*' 2>/dev/null | head -1 || true)"
  [ -n "$SRC_DIR" ] && break
done
[ -n "$SRC_DIR" ] || fail "找不到 gdal-src 源码目录"

OUT="$ROOT/build/gdal"
rm -rf "$OUT"
mkdir -p "$OUT/lib" "$OUT/include"
cp -f "$LIBGDAL" "$OUT/lib/libgdal.a"
if [ -d "$SRC_DIR/source" ]; then
  while IFS= read -r -d '' header; do
    cp -f "$header" "$OUT/include/" 2>/dev/null || true
  done < <(find "$SRC_DIR/source/gcore" "$SRC_DIR/source/ogr" "$SRC_DIR/source/osr" \
    "$SRC_DIR/source/port" "$SRC_DIR/source/alg" "$SRC_DIR/source/cpl" \
    -maxdepth 1 -name '*.h' -print0 2>/dev/null)
fi
echo "    libgdal.a: $LIBGDAL ($(du -h "$OUT/lib/libgdal.a" | awk '{print $1}'))"
echo "    头文件: $(find "$OUT/include" -name '*.h' | wc -l | tr -d ' ') 个"

echo "==> 3/4 打包 HGISGDAL.xcframework"
XCFRAMEWORK="$OUT/HGISGDAL.xcframework"
if command -v xcodebuild >/dev/null 2>&1; then
  if xcodebuild -create-xcframework -library "$OUT/lib/libgdal.a" -headers "$OUT/include" \
    -output "$XCFRAMEWORK" >/dev/null 2>&1; then
    echo "    xcframework: $XCFRAMEWORK"
  else
    echo "    xcodebuild 打包失败，退化为 build/gdal 静态库与头文件" >&2
    rm -rf "$XCFRAMEWORK"
  fi
else
  echo "    未找到 xcodebuild，跳过 xcframework，保留 build/gdal 静态库与头文件"
fi

echo "==> 4/4 写入清单"
{
  echo "gdal_src=$(basename "$SRC_DIR")"
  echo "profile=$PROFILE"
  echo "libgdal=lib/libgdal.a"
  echo "libgdal_bytes=$(stat -f%z "$OUT/lib/libgdal.a" 2>/dev/null || stat -c%s "$OUT/lib/libgdal.a")"
  echo "headers=$(find "$OUT/include" -name '*.h' | wc -l | tr -d ' ')"
  echo "built_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$OUT/manifest.txt"

echo "build_gdal_xcframework: OK"
