#!/usr/bin/env bash
# HGIS 开发环境自检脚本（T0030 后新增，见 docs/15-新人贡献指南.md）
# 用法：./scripts/bootstrap.sh [--run-ci]
# 仅做检查与提示，不自动安装系统软件，不修改仓库文件。
set -uo pipefail

RUN_CI=0
for arg in "$@"; do
  case "$arg" in
    --run-ci) RUN_CI=1 ;;
    -h|--help)
      echo "用法: ./scripts/bootstrap.sh [--run-ci]"
      echo "  --run-ci   自检通过后运行 cargo xtask ci"
      echo ""
      echo "文档链接检查：./scripts/check_doc_links.sh"
      echo "  扫描 README.md、docs/*.md 与根目录 *.md 中的 Markdown 相对链接，"
      echo "  发现坏链时打印 文件:行号 并返回非零退出码。"
      exit 0
      ;;
    *)
      echo "未知参数: ${arg}（--help 查看用法）" >&2
      exit 2
      ;;
  esac
done

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

pass=0
warn=0
fail=0
ok()   { printf '  [OK]   %s\n' "$*"; pass=$((pass + 1)); }
note() { printf '  [WARN] %s\n' "$*"; warn=$((warn + 1)); }
bad()  { printf '  [FAIL] %s\n' "$*"; fail=$((fail + 1)); }

echo "==> HGIS 开发环境自检 ($(pwd))"

echo "-- 系统"
if [ "$(uname -s)" = "Darwin" ]; then
  ok "macOS $(sw_vers -productVersion 2>/dev/null || echo '?') / $(uname -m)"
else
  note "非 macOS 系统：仅支持纯 Rust crate（Swift 应用与 GDAL 检查需在 macOS 运行）"
fi

echo "-- Rust 工具链"
if command -v rustc >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  version="$(rustc --version | awk '{print $2}')"
  major="$(printf '%s' "$version" | cut -d. -f1)"
  minor="$(printf '%s' "$version" | cut -d. -f2)"
  if [ "${major:-0}" -gt 1 ] || { [ "${major:-0}" -eq 1 ] && [ "${minor:-0}" -ge 85 ]; }; then
    ok "rustc ${version}（要求 >= 1.85）"
  else
    bad "rustc ${version} 过旧（要求 >= 1.85）：rustup update stable"
  fi
  if cargo fmt --version >/dev/null 2>&1; then ok "rustfmt 可用"; else bad "缺少 rustfmt：rustup component add rustfmt"; fi
  if cargo clippy --version >/dev/null 2>&1; then ok "clippy 可用"; else bad "缺少 clippy：rustup component add clippy"; fi
else
  bad "未找到 rustc/cargo：请安装 https://rustup.rs"
fi

echo "-- 构建工具"
if command -v cmake >/dev/null 2>&1; then
  ok "cmake $(cmake --version | head -1 | awk '{print $3}')"
else
  note "未找到 cmake：构建内置 PROJ（hgis-geom 默认特性）与 GDAL 需要，macOS 可 brew install cmake"
fi
if command -v git >/dev/null 2>&1; then ok "git $(git --version | awk '{print $3}')"; else bad "未找到 git"; fi

echo "-- Swift / Xcode（仅 Swift 应用与 FFI 需要）"
if command -v swift >/dev/null 2>&1; then
  ok "swift $(swift --version 2>/dev/null | head -1 | sed 's/^.*version //;s/ .*//')"
else
  note "未找到 swift：无法构建 apps/HGIS（纯 Rust 贡献可忽略）"
fi
if xcode-select -p >/dev/null 2>&1; then
  ok "Xcode CLT: $(xcode-select -p)"
else
  note "未检测到 Xcode Command Line Tools：xcode-select --install"
fi

echo "-- 可选工具"
if command -v cargo-nextest >/dev/null 2>&1; then
  ok "cargo-nextest 可用（CI 使用）"
else
  note "未安装 cargo-nextest：cargo xtask ci 会回退到 cargo test；建议 cargo install cargo-nextest --locked"
fi
if command -v gh >/dev/null 2>&1; then
  ok "gh CLI 可用"
else
  note "未安装 gh CLI（可选）"
fi

echo "-- 磁盘空间"
avail_kb="$(df -Pk . 2>/dev/null | awk 'NR==2 {print $4}')"
if [ -n "${avail_kb:-}" ]; then
  avail_gb=$((avail_kb / 1024 / 1024))
  if [ "$avail_gb" -ge 15 ]; then
    ok "可用空间约 ${avail_gb} GB（建议 >= 15 GB，含 target/ 与可选 GDAL 构建）"
  elif [ "$avail_gb" -ge 5 ]; then
    note "可用空间约 ${avail_gb} GB：纯 Rust 开发够用，内置 GDAL 构建建议 >= 15 GB"
  else
    bad "可用空间仅 ${avail_gb} GB：请清理磁盘后再构建（GDAL debug 静态库约 509 MB 且 target 较大）"
  fi
else
  note "无法检测磁盘空间"
fi

echo
echo "自检结果: $pass 项通过, $warn 项提示, $fail 项失败"
if [ "$fail" -gt 0 ]; then
  echo "请先修复 FAIL 项；更多帮助见 docs/15-新人贡献指南.md" >&2
  exit 1
fi

if [ "$RUN_CI" -eq 1 ]; then
  echo
  echo "==> 运行 cargo xtask ci（首次构建可能需要数分钟）"
  cargo xtask ci
fi

echo "环境可用。下一步："
echo "  - 纯 Rust 验证：cargo test -p hgis-data（或 -p hgis-geom / hgis-render）"
echo "  - 完整门禁：cargo xtask ci"
echo "  - Swift 应用：./apps/HGIS/scripts/build.sh debug && ./apps/HGIS/scripts/test.sh"
echo "  - 文档链接检查：./scripts/check_doc_links.sh"
echo "  - 挑选任务：https://github.com/chao-a-chao/HGIS/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22"
echo "  - 贡献流程：docs/15-新人贡献指南.md 与 CONTRIBUTING.md"
