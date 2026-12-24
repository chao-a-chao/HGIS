#!/usr/bin/env python3
"""把 docs/18 的团队任务分配同步为 GitHub Issue（含里程碑与标签）。

数据来源：plan/team-task-issues.json（任务正文、标签、里程碑、验证命令）。
用法（需要已登录且对仓库有 write 权限的 gh CLI）：
    python3 scripts/github_sync_tasks.py --dry-run
    python3 scripts/github_sync_tasks.py
    python3 scripts/github_sync_tasks.py --assignee chao-a-chao   # 同时指派负责人

说明：
- 幂等：按 Issue 标题去重，已存在则跳过；
- 自动补建缺少的标签与里程碑；
- GitHub Project 看板需 token 具备 project 权限（gh auth refresh -s project,read:project），
  本脚本不处理，见 docs/16。
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "plan" / "team-task-issues.json"
REPO = "chao-a-chao/HGIS"
OWNER, NAME = REPO.split("/", 1)


def blob(path: str) -> str:
    """返回仓库内文件的 GitHub 链接（中文路径做百分号编码）。"""
    return f"https://github.com/{REPO}/blob/main/{urllib.parse.quote(path)}"


def run(cmd: list[str], *, check: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=True, check=False)
    if check and result.returncode != 0:
        sys.stderr.write(result.stdout or "")
        sys.stderr.write(result.stderr or "")
        raise SystemExit(f"命令失败 ({result.returncode}): {' '.join(cmd)}")
    return result


def gh_available() -> bool:
    if shutil.which("gh") is None:
        print("未找到 gh CLI，请先安装并登录：https://cli.github.com/", file=sys.stderr)
        return False
    if run(["gh", "auth", "status"], check=False).returncode != 0:
        print("gh 尚未登录，请先运行 gh auth login", file=sys.stderr)
        return False
    return True


def existing_labels() -> set[str]:
    out = run(["gh", "label", "list", "--repo", REPO, "--json", "name", "--limit", "200"]).stdout
    return {item["name"] for item in json.loads(out)}


def existing_milestones() -> set[str]:
    out = run(
        ["gh", "api", f"repos/{REPO}/milestones?state=all&per_page=100"]
    ).stdout
    return {item["title"] for item in json.loads(out)}


def existing_issue_titles() -> set[str]:
    out = run(
        ["gh", "issue", "list", "--repo", REPO, "--state", "all", "--limit", "500", "--json", "title"]
    ).stdout
    return {item["title"] for item in json.loads(out)}


def ensure_labels(items: list[list[str]], dry_run: bool) -> None:
    if not items:
        return
    print("==> 标签")
    existing = existing_labels() if not dry_run else set()
    for name, color, description in items:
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


def ensure_milestones(items: list[dict], dry_run: bool) -> None:
    if not items:
        return
    print("==> 里程碑")
    existing = existing_milestones() if not dry_run else set()
    for item in items:
        title = item["title"]
        if title in existing:
            print(f"  [skip] 已存在: {title}")
            continue
        if dry_run:
            print(f"  [dry-run] 创建里程碑: {title}")
            continue
        run(
            [
                "gh",
                "api",
                f"repos/{REPO}/milestones",
                "-f",
                f"title={title}",
                "-f",
                f"description={item.get('description', '')}",
            ]
        )
        print(f"  [ok] 创建里程碑: {title}")


def compose_body(task: dict) -> str:
    verify = "\n".join(task.get("verify", []))
    footer = f"""## 验证命令

```bash
{verify}
```

## 贡献流程提醒

- 认领前请在本 Issue 评论说明思路与拆分计划，Owner 确认后再开 PR（避免重复劳动与接口冲突）；
- 分支命名 `{task.get("branch", "feat/Txxxx-short-name")}`，一个任务一个 PR，目标 ≤ 400 行有效变更（不含测试数据/生成代码），超出请拆分为可独立合并的切片；
- 提交请使用 `git commit -s`（DCO 签署）；PR 描述须包含 `I have read and agree to the HGIS CLA v1.0`、任务 ID、变更点、验证输出摘要与风险/未完成项；
- 涉及界面或渲染的改动请附截图或离屏像素断言；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并，见 [GOVERNANCE.md]({blob("GOVERNANCE.md")})；
- 角色分工、DoD 与评审清单见 [docs/18-团队任务分配与代码质量把控.md]({blob("docs/18-团队任务分配与代码质量把控.md")})；环境搭建与首个 PR 见 [docs/15-新人贡献指南.md]({blob("docs/15-新人贡献指南.md")})；任务事实来源为 `plan/backlog.yaml`。
"""
    return task["body"].rstrip() + "\n\n" + footer


def create_issues(tasks: list[dict], dry_run: bool, assignee: str | None) -> None:
    print("==> 团队任务 Issue")
    existing = existing_issue_titles() if not dry_run else set()
    created = 0
    for task in tasks:
        title = task["title"]
        if title in existing:
            print(f"  [skip] 已存在: {title}")
            continue
        labels = ",".join(task["labels"])
        milestone = task.get("milestone", "")
        if dry_run:
            print(f"  [dry-run] 创建 Issue: {title}  [{labels}]  milestone={milestone}")
            continue
        body_file = ROOT / "target" / f"issue-body-{task['task_id']}.md"
        body_file.parent.mkdir(parents=True, exist_ok=True)
        body_file.write_text(compose_body(task), encoding="utf-8")
        cmd = [
            "gh",
            "issue",
            "create",
            "--repo",
            REPO,
            "--title",
            title,
            "--body-file",
            str(body_file),
            "--label",
            labels,
        ]
        if milestone:
            cmd += ["--milestone", milestone]
        if assignee:
            cmd += ["--assignee", assignee]
        result = run(cmd)
        url = (result.stdout or "").strip().splitlines()[-1] if result.stdout else ""
        print(f"  [ok] {title} -> {url}")
        created += 1
    print(f"共处理 {len(tasks)} 个任务，新创建 {created} 个 Issue。")


def main() -> int:
    parser = argparse.ArgumentParser(description="同步 HGIS 团队任务到 GitHub Issue")
    parser.add_argument("--dry-run", action="store_true", help="只打印将执行的操作")
    parser.add_argument("--assignee", default="", help="指派给某个 GitHub 用户名（默认不指派，等待认领）")
    parser.add_argument("--skip-labels", action="store_true", help="跳过标签同步")
    parser.add_argument("--skip-milestones", action="store_true", help="跳过里程碑同步")
    args = parser.parse_args()

    if not DATA.exists():
        print(f"找不到 {DATA}", file=sys.stderr)
        return 1
    data = json.loads(DATA.read_text(encoding="utf-8"))
    if not args.dry_run and not gh_available():
        return 1

    if not args.skip_labels:
        ensure_labels(data.get("labels", []), args.dry_run)
    if not args.skip_milestones:
        ensure_milestones(data.get("milestones", []), args.dry_run)
    create_issues(data["tasks"], args.dry_run, args.assignee or None)
    if not args.dry_run:
        print(
            "\n提示：Project 看板需 token 具备 project 权限："
            "`gh auth refresh -s project,read:project` 后到仓库 Projects 创建 Board，"
            "列建议 Todo / In Progress / Review / Done；Issue 会自动出现在 Backlog。"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
