#!/usr/bin/env bash
# 构建 HGIS 应用壳（SwiftPM；不依赖 Xcode 工程文件）
set -euo pipefail

cd "$(dirname "$0")/.."

CONFIG="${1:-debug}"
CONFIG="$(printf '%s' "$CONFIG" | tr '[:upper:]' '[:lower:]')"
swift build --disable-sandbox -c "$CONFIG"
