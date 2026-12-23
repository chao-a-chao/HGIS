#!/usr/bin/env bash
# 构建 HGIS 应用壳（SwiftPM；不依赖 Xcode 工程文件）
set -euo pipefail

cd "$(dirname "$0")/.."

CONFIG="${1:-debug}"
CONFIG="$(printf '%s' "$CONFIG" | tr '[:upper:]' '[:lower:]')"

export PATH="$HOME/.cargo/bin:$PATH"
ROOT="$(cd ../.. && pwd)"

# 先生成/刷新 UniFFI 绑定与链接用静态库（可重复执行，内容不变时不改写文件）
if [ "$CONFIG" = "release" ]; then
  (cd "$ROOT" && cargo xtask gen-bindings --release)
else
  (cd "$ROOT" && cargo xtask gen-bindings)
fi

export HGIS_FFI_PROFILE="$CONFIG"
swift build --disable-sandbox -c "$CONFIG"
