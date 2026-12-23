#!/usr/bin/env bash
# 检查 PROJ 静态构建与打包数据（T0011）。
# 验证：
#   1. libproj.a 由 proj-sys 从源码静态构建；
#   2. proj.db 存在且为有效 SQLite 数据库；
#   3. 链接了 proj 特性的测试二进制不动态依赖 libproj（静态链接）；
#   4. 若已打包 HGIS.app，则其可执行文件不依赖 libproj 动态库且 Resources/proj/proj.db 已暂存。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

fail() {
  echo "check_proj FAILED: $*" >&2
  exit 1
}

echo "==> 1/4 构建 hgis-geom（feature = proj）"
cargo build -p hgis-geom --features proj

LIBPROJ="$(find target -path '*proj-sys*/out/lib/libproj.a' 2>/dev/null | head -1 || true)"
[ -n "$LIBPROJ" ] && [ -f "$LIBPROJ" ] || fail "找不到静态库 libproj.a（proj-sys 未以 bundled_proj 构建？）"
echo "    libproj.a: $LIBPROJ ($(du -h "$LIBPROJ" | awk '{print $1}'))"

PROJ_DB="$(find target -path '*proj-sys*/out/share/proj/proj.db' 2>/dev/null | head -1 || true)"
[ -n "$PROJ_DB" ] && [ -f "$PROJ_DB" ] || fail "找不到 proj.db"
head -c 15 "$PROJ_DB" | grep -q 'SQLite format 3' || fail "proj.db 不是有效的 SQLite 数据库: $PROJ_DB"
echo "    proj.db: $PROJ_DB ($(du -h "$PROJ_DB" | awk '{print $1}'))"

echo "==> 2/4 编译 proj 特性测试二进制"
cargo test -p hgis-geom --features proj --no-run >/dev/null

echo "==> 3/4 检查测试二进制不依赖系统 libproj 动态库"
TEST_BIN="$(find target/debug -type f -name 'geometry-*' -perm -111 ! -name '*.d' -print0 2>/dev/null | xargs -0 ls -t 2>/dev/null | head -1 || true)"
[ -n "$TEST_BIN" ] || fail "找不到 hgis-geom 集成测试二进制"
if otool -L "$TEST_BIN" | grep -qi 'libproj'; then
  otool -L "$TEST_BIN" | grep -i 'libproj' >&2
  fail "测试二进制动态链接了 libproj（应为静态链接）"
fi
echo "    静态链接 OK: $(basename "$TEST_BIN") 无 libproj 动态依赖"

echo "==> 4/4 检查打包产物（若已存在）"
if [ -f build/HGIS.app/Contents/MacOS/HGIS ]; then
  if otool -L build/HGIS.app/Contents/MacOS/HGIS | grep -qi 'libproj'; then
    fail "HGIS.app 动态链接了 libproj"
  fi
  [ -f build/HGIS.app/Contents/Resources/proj/proj.db ] || fail "HGIS.app 缺少 Resources/proj/proj.db"
  echo "    HGIS.app: 无 libproj 动态依赖，proj.db 已暂存"
else
  echo "    build/HGIS.app 尚未生成，跳过（build_app.sh 会自动暂存 proj.db）"
fi

echo "check_proj: OK"
