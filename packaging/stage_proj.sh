#!/usr/bin/env bash
# 把 PROJ 数据（proj.db / proj.ini）暂存到指定目录（T0011 打包策略）。
# 用法: ./packaging/stage_proj.sh <目标目录> [debug|release]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:?用法: stage_proj.sh <目标目录> [profile]}"
PROFILE="${2:-release}"

SRC_DIR="$ROOT/target/$PROFILE/build"
if [ ! -d "$SRC_DIR" ]; then
  SRC_DIR="$ROOT/target/debug/build"
fi

PROJ_DB="$(find "$SRC_DIR" -path '*proj-sys*/out/share/proj/proj.db' 2>/dev/null | head -1 || true)"
if [ -z "$PROJ_DB" ]; then
  PROJ_DB="$(find "$SRC_DIR" -path '*proj-sys*/out/build/data/proj.db' 2>/dev/null | head -1 || true)"
fi
if [ -z "$PROJ_DB" ] || [ ! -f "$PROJ_DB" ]; then
  echo "error: 找不到 proj.db（请先运行: cargo build -p hgis-geom --features proj）" >&2
  exit 1
fi

mkdir -p "$DEST"
cp -f "$PROJ_DB" "$DEST/proj.db"

PROJ_INI="$(dirname "$PROJ_DB")/proj.ini"
if [ -f "$PROJ_INI" ]; then
  cp -f "$PROJ_INI" "$DEST/proj.ini"
fi

echo "staged proj data: $PROJ_DB -> $DEST/proj.db ($(du -h "$DEST/proj.db" | awk '{print $1}'))"
