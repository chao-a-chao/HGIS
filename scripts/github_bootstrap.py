#!/usr/bin/env python3
"""HGIS GitHub 社区初始化脚本：创建推荐标签、按清单创建 good first issues，并尝试创建 Project。

用法（需要已登录的 gh CLI，且对仓库有 write 权限）：
    python3 scripts/github_bootstrap.py --labels-only
    python3 scripts/github_bootstrap.py --issues-only
    python3 scripts/github_bootstrap.py --dry-run
    python3 scripts/github_bootstrap.py

数据来源：plan/good-first-issues.json
注意：
- 已存在的标签/标题相同的 Issue 会跳过（幂等，可重复执行）；
- 创建 GitHub Project 需要 token 具备 project 权限（gh auth refresh -s project）；
  若失败脚本会打印手动创建步骤，不影响标签与 Issue 的创建。
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "plan" / "good-first-issues.json"

REPO = "chao-a-chao/HGIS"

LABELS = [
    ("area/core", "1f883d", "核心：错误/配置/取消令牌/内存预算/日志"),
    ("area/geom", "1f883d", "几何：坐标系、测地、投影、单位"),
    ("area/data", "1f883d", "数据：Shapefile/GeoPackage/GeoJSON/CSV/GeoTIFF/属性表/索引"),
    ("area/render", "1f883d", "渲染：wgpu 画布、相机、绘制管线、LOD"),
    ("area/swift", "1f883d", "macOS 应用壳：SwiftUI/AppKit/UniFFI 桥接"),
    ("area/cli", "1f883d", "命令行工具 hgis-cli"),
    ("area/docs", "1f883d", "文档、示例、翻译与口径说明"),
    ("area/devx", "1f883d", "开发体验：脚本、CI、工具链"),
    ("area/gdal", "1f883d", "GDAL 兼容层与打包"),
    ("difficulty/easy", "c5def5", "入门难度：约 1–3 小时，无需深厚领域背景"),
    ("difficulty/medium", "fbca04", "中等难度：约半天，需要熟悉对应模块"),
    ("difficulty/hard", "d93f0b", "高难度：跨模块或需要设计评审"),
    ("good first issue", "7057ff", "适合首次贡献者的入门任务（需作者审核合并）"),
    ("help wanted", "008672", "欢迎社区协助的任务"),
    ("commercial", "5319e7", "商业授权 / 公司 CLA / 机构赞助咨询"),
]


def run(cmd: list[str], *, check: bool = True, capture: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        text=True,
        capture_output=capture,
        check=False,
    )
    if check and result.returncode != 0:
        sys.stderr.write(result.stdout or "")
        sys.stderr.write(result.stderr or "")
        raise SystemExit(f"命令失败 ({result.returncode}): {' '.join(cmd)}")
    return result


def gh_available() -> bool:
    if shutil.which("gh") is None:
        print("未找到 gh CLI，请先安装并登录：https://cli.github.com/", file=sys.stderr)
        return False
    auth = run(["gh", "auth", "status"], check=False)
    if auth.returncode != 0:
        print("gh 尚未登录，请先运行 gh auth login", file=sys.stderr)
        return False
    return True


def existing_labels() -> set[str]:
    out = run(["gh", "label", "list", "--repo", REPO, "--json", "name", "--limit", "200"]).stdout
    return {item["name"] for item in json.loads(out)}


def existing_issue_titles() -> set[str]:
    out = run(
        ["gh", "issue", "list", "--repo", REPO, "--state", "all", "--limit", "300", "--json", "title"]
    ).stdout
    return {item["title"] for item in json.loads(out)}


def ensure_labels(dry_run: bool) -> None:
    print("==> 标签")
    existing = existing_labels() if not dry_run else set()
    for name, color, description in LABELS:
        if name in existing:
            print(f"  [skip] 已存在: {name}")
            continue
        if dry_run:
            print(f"  [dry-run] 创建标签: {name} #{color}")
            continue
        run(
            [
                "gh",
                "label",
                "create",
                name,
                "--repo",
                REPO,
                "--color",
                color,
                "--description",
                description,
            ]
        )
        print(f"  [ok] 创建标签: {name}")


def ensure_issues(dry_run: bool) -> None:
    print("==> Good First Issues")
    issues = json.loads(DATA.read_text(encoding="utf-8"))
    existing = existing_issue_titles() if not dry_run else set()
    created = 0
    for item in issues:
        title = item["title"]
        if title in existing:
            print(f"  [skip] 已存在: {title}")
            continue
        labels = ",".join(item["labels"])
        if dry_run:
            print(f"  [dry-run] 创建 Issue: {title}  [{labels}]")
            continue
        result = run(
            [
                "gh",
                "issue",
                "create",
                "--repo",
                REPO,
                "--title",
                title,
                "--body",
                item["body"],
                "--label",
                labels,
            ]
        )
        url = (result.stdout or "").strip().splitlines()[-1] if result.stdout else ""
        print(f"  [ok] {title} -> {url}")
        created += 1
    print(f"共处理 {len(issues)} 个入门任务，新创建 {created} 个。")


def try_create_project(dry_run: bool) -> None:
    print("==> GitHub Project")
    if dry_run:
        print("  [dry-run] gh project create --owner chao-a-chao --title 'HGIS 开发看板'")
        return
    result = run(
        ["gh", "project", "create", "--owner", "chao-a-chao", "--title", "HGIS 开发看板"],
        check=False,
    )
    if result.returncode == 0:
        print("  [ok] 已创建 Project（可按列 Backlog / Ready / In Progress / Review / Done 配置）")
    else:
        message = (result.stderr or result.stdout or "").strip().splitlines()[:2]
        print("  [skip] 无法通过 CLI 创建 Project（通常缺少 project 权限）")
        for line in message:
            print(f"         {line}")
        print(
            "         手动步骤：GitHub 仓库 → Projects → New project → Board，"
            "列建议 Todo / In Progress / Review / Done；"
            "或运行 `gh auth refresh -s project` 后重试。"
        )
        print("         详见 docs/16-GitHub社区配置与Good-First-Issues.md")


def main() -> int:
    parser = argparse.ArgumentParser(description="初始化 HGIS 的 GitHub 标签、入门 Issue 与 Project")
    parser.add_argument("--labels-only", action="store_true", help="仅同步标签")
    parser.add_argument("--issues-only", action="store_true", help="仅创建 Issue")
    parser.add_argument("--dry-run", action="store_true", help="只打印将执行的操作")
    parser.add_argument("--skip-project", action="store_true", help="跳过 Project 创建")
    args = parser.parse_args()

    if not DATA.exists():
        print(f"找不到 {DATA}", file=sys.stderr)
        return 1
    if not args.dry_run and not gh_available():
        return 1
    if args.labels_only and args.issues_only:
        parser.error("--labels-only 与 --issues-only 不能同时指定")

    if not args.issues_only:
        ensure_labels(args.dry_run)
    if not args.labels_only:
        ensure_issues(args.dry_run)
    if not args.labels_only and not args.skip_project:
        try_create_project(args.dry_run)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
