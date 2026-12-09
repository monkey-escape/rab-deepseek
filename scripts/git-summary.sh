#!/usr/bin/env bash
# 一次输出 git 摘要：分支/同步、改动计数、最近提交、文件级统计。
#
# 用法：
#   bash scripts/git-summary.sh                  # 默认摘要
#   bash scripts/git-summary.sh --files 30       # 文件统计最多 30 行（默认 15）
#   bash scripts/git-summary.sh --commits 10     # 最近提交条数（默认 5）
#   bash scripts/git-summary.sh --range main..HEAD
#   bash scripts/git-summary.sh --untracked 10   # 未跟踪条目上限（默认 5）
#
# 只做只读查询，不修改仓库；输出为中文单屏文本。

set -euo pipefail

files_limit=15
commits_limit=5
untracked_limit=5
range=""

usage() {
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --files)
            files_limit="${2:?--files 需要取值}"
            shift 2
            ;;
        --commits)
            commits_limit="${2:?--commits 需要取值}"
            shift 2
            ;;
        --untracked)
            untracked_limit="${2:?--untracked 需要取值}"
            shift 2
            ;;
        --range)
            range="${2:?--range 需要取值}"
            shift 2
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "未知参数：$1" >&2
            exit 2
            ;;
    esac
done

for value in "$files_limit" "$commits_limit" "$untracked_limit"; do
    [[ "$value" =~ ^[0-9]+$ ]] || {
        echo "错误：行数上限必须是非负整数（收到 $value）" >&2
        exit 2
    }
done

if ! git rev-parse --git-dir >/dev/null 2>&1; then
    echo "错误：当前目录不是 git 仓库" >&2
    exit 1
fi

branch=$(git branch --show-current 2>/dev/null || true)
[[ -z "$branch" ]] && branch="（detached HEAD）"
echo "分支：$branch"

upstream=$(git rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)
if [[ -n "$upstream" ]]; then
    read -r ahead behind <<<"$(git rev-list --left-right --count "HEAD...$upstream")"
    echo "上游：$upstream（领先 $ahead，落后 $behind）"
else
    echo "上游：（未设置）"
fi

if [[ -n "$range" ]]; then
    echo "范围：$range"
    commits=$(git rev-list --count "$range" 2>/dev/null || echo "0")
    echo "提交数：$commits"
    echo "提交列表（前 $commits_limit 条）："
    git log --oneline -n "$commits_limit" "$range" | sed 's/^/  /'
    echo "文件统计（前 $files_limit 行）："
    git diff --stat "$range" | head -n "$files_limit" || true
    exit 0
fi

staged=$(git diff --cached --name-only | wc -l | tr -d ' ')
unstaged=$(git diff --name-only | wc -l | tr -d ' ')
untracked=$(git ls-files --others --exclude-standard | wc -l | tr -d ' ')
echo "工作区：已暂存 $staged，未暂存 $unstaged，未跟踪 $untracked"

if [[ "$commits_limit" -gt 0 ]]; then
    echo "最近提交（$commits_limit 条）："
    git log --oneline -n "$commits_limit" | sed 's/^/  /'
fi

if [[ "$files_limit" -gt 0 ]]; then
    stat=$(git diff --stat HEAD 2>/dev/null | head -n "$files_limit" || true)
    if [[ -n "$stat" ]]; then
        echo "文件统计（相对 HEAD，前 $files_limit 行）："
        printf '%s\n' "$stat"
    fi
fi

if [[ "$untracked" -gt 0 && "$untracked_limit" -gt 0 ]]; then
    echo "未跟踪（前 $untracked_limit 条）："
    git ls-files --others --exclude-standard | head -n "$untracked_limit" | sed 's/^/  /'
fi
