#!/usr/bin/env bash
# HGIS 文档链接检查脚本
# 用法: ./scripts/check_doc_links.sh
#
# 扫描 README.md、docs/*.md 与根目录 *.md 中的 Markdown 相对链接：
#   - 校验目标文件是否存在（相对链接，按引用文件所在目录解析）；
#   - 对 #anchor 锚点做基础提示（不阻塞，退出码仍为 0）；
#   - 忽略 http(s)://、mailto: 与代码块内示例链接；
#   - 发现坏链时打印 文件:行号 与目标，返回非零退出码；
#   - 全部通过时打印统计摘要，返回 0。
#
# 零外部依赖：仅需 bash 与 python3（POSIX/macOS 默认可用）。
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export HGIS_REPO_ROOT="$ROOT"

exec python3 - <<'PYEOF'
import os, re, sys, glob

ROOT = os.environ.get("HGIS_REPO_ROOT")
if not ROOT:
    print("错误：未找到仓库根目录（HGIS_REPO_ROOT）", file=sys.stderr)
    sys.exit(2)

# 扫描范围：README.md、docs/*.md、根目录 *.md（去重）
seen = set()
files = []
patterns = [os.path.join(ROOT, "README.md"), os.path.join(ROOT, "docs", "*.md"), os.path.join(ROOT, "*.md")]
for pat in patterns:
    for fp in glob.glob(pat):
        if fp not in seen:
            seen.add(fp)
            files.append(fp)
files.sort()

bad = []
checked = 0
anchor_hints = 0


def strip_code_blocks(text):
    # 去掉围栏代码块 ```...```（按行置空，保持行号与原文件一致）
    lines = text.split("\n")
    out = []
    in_fence = False
    for ln in lines:
        stripped = ln.strip()
        if stripped.startswith("```"):
            in_fence = not in_fence
            out.append("")
            continue
        if in_fence:
            out.append("")
            continue
        # 去掉缩进代码块（每行以 4 个空格或制表符开头），置空以保持行号
        if re.match(r"^(    |\t)", ln):
            out.append("")
            continue
        out.append(ln)
    return "\n".join(out)


def slugify(title):
    s = re.sub(r"[^\w\s-]", "", title).strip().lower()
    s = re.sub(r"[\s]+", "-", s)
    return s


for fp in files:
    if not os.path.isfile(fp):
        continue
    with open(fp, encoding="utf-8") as f:
        text = f.read()
    text = strip_code_blocks(text)
    rel = os.path.relpath(fp, ROOT)
    for i, line in enumerate(text.splitlines(), 1):
        for m in re.finditer(r"\[([^\]]*)\]\(([^)]+)\)", line):
            url = m.group(2)
            # 忽略绝对 URL 与邮件链接
            if url.startswith(("http://", "https://", "mailto:")):
                continue
            target = url.split("#")[0]
            # Rust 内文档路径（crate::/self::/super::...）不是文件链接，忽略
            if re.match(r"^(crate|self|super)::", target) or "::" in target:
                continue
            # 纯锚点链接（同页），仅提示不阻塞
            if target == "":
                anchor_hints += 1
                continue
            checked += 1
            base = os.path.dirname(fp)
            cand = os.path.normpath(os.path.join(base, target))
            if not os.path.isfile(cand):
                bad.append((rel, i, url, cand))
                continue
            # 对带锚点的链接做基础锚点校验（不阻塞）
            if "#" in url:
                anchor = url.split("#", 1)[1]
                if anchor:
                    try:
                        with open(cand, encoding="utf-8") as tf:
                            ttext = tf.read()
                    except Exception:
                        ttext = ""
                    found = False
                    for h in re.finditer(r"^#{1,6}\s+(.+)$", ttext, re.M):
                        title = h.group(1).strip()
                        if slugify(title) == anchor.lower():
                            found = True
                            break
                    if not found:
                        anchor_hints += 1
                        print(
                            f"[hint] {rel}:{i} 锚点可能失效: {url} -> {cand} "
                            f"(未在标题中找到锚点 '{anchor}')"
                        )

if bad:
    print(f"发现 {len(bad)} 个坏链：")
    for rel, i, url, cand in bad:
        print(f"  {rel}:{i} -> {url}   (目标不存在: {cand})")
    print(
        f"共检查 {checked} 个相对链接，{len(bad)} 个坏链，{anchor_hints} 个锚点提示（不阻塞）。"
    )
    sys.exit(1)
else:
    print(
        f"所有相对链接正常（共检查 {checked} 个相对链接，{anchor_hints} 个锚点提示，不阻塞）。"
    )
    sys.exit(0)
PYEOF
