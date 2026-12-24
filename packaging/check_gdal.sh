#!/usr/bin/env bash
# 检查内置 GDAL 静态构建与 FileGDB / GeoTIFF 读取（T0026）。
# 验证：
#   1. gdal 特性由 gdal-src 从源码静态构建 libgdal.a（不依赖系统 GDAL）；
#   2. 链接了 gdal 特性的测试二进制不动态依赖 libgdal；
#   3. 运行 fgdb / gdal_ 测试（FileGDB 图层/Schema/CRS/空间过滤 + GDAL 与纯 Rust GeoTIFF 交叉验证）。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
export CMAKE_BUILD_PARALLEL_LEVEL="${CMAKE_BUILD_PARALLEL_LEVEL:-$(sysctl -n hw.ncpu 2>/dev/null || echo 4)}"

fail() {
  echo "check_gdal FAILED: $*" >&2
  exit 1
}

echo "==> 1/3 构建 hgis-data（feature = gdal，内置静态 GDAL）"
cargo build -p hgis-data --features gdal

LIBGDAL="$(find target/debug -path '*gdal-src*/out*' -name 'libgdal.a' 2>/dev/null | head -1 || true)"
[ -n "$LIBGDAL" ] && [ -f "$LIBGDAL" ] || fail "找不到静态库 libgdal.a（gdal-src 未以 bundled 构建？）"
ar t "$LIBGDAL" | grep -q 'gdal' || fail "libgdal.a 不是有效的静态归档: $LIBGDAL"
echo "    libgdal.a: $LIBGDAL ($(du -h "$LIBGDAL" | awk '{print $1}'))"

# 确认没有构建脚本通过 pkg-config 使用系统 GDAL
if [ -f "$ROOT/.cargo/config.toml" ] && grep -q 'GDAL_LIB_DIR\|GDAL_INCLUDE_DIR' "$ROOT/.cargo/config.toml" 2>/dev/null; then
  fail "发现外部 GDAL 路径配置，应仅使用内置静态构建"
fi

echo "==> 2/3 检查测试二进制不依赖系统/动态 libgdal"
cargo test -p hgis-data --features gdal --no-run >/dev/null
TEST_BIN="$(find target/debug -type f -name 'hgis_data-*' -perm -111 ! -name '*.d' -print0 2>/dev/null | xargs -0 ls -t 2>/dev/null | head -1 || true)"
[ -n "$TEST_BIN" ] || fail "找不到 hgis-data 测试二进制"
if otool -L "$TEST_BIN" | grep -qi 'libgdal'; then
  otool -L "$TEST_BIN" | grep -i 'libgdal' >&2
  fail "测试二进制动态链接了 libgdal（应为静态链接）"
fi
echo "    静态链接 OK: $(basename "$TEST_BIN") 无 libgdal 动态依赖"

echo "==> 3/3 运行 GDAL 兼容层测试（FileGDB / GeoTIFF / 驱动）"
cargo test -p hgis-data --features gdal fgdb
cargo test -p hgis-data --features gdal gdal_

echo "check_gdal: OK"
