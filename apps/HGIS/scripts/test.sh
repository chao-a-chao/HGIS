#!/usr/bin/env bash
# 运行 HGIS 应用壳单元测试
set -euo pipefail

cd "$(dirname "$0")/.."

swift test --disable-sandbox
