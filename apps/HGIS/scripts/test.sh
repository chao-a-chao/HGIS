#!/usr/bin/env bash
# 运行 HGIS 应用壳单元测试
set -euo pipefail

cd "$(dirname "$0")/.."

export PATH="$HOME/.cargo/bin:$PATH"
ROOT="$(cd ../.. && pwd)"

(cd "$ROOT" && cargo xtask gen-bindings)

export HGIS_FFI_PROFILE="debug"
swift test --disable-sandbox
