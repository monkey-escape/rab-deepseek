#!/usr/bin/env bash
# 检查仓库内文本文件的行尾：索引与工作区都必须是 LF。
#
# 用法：
#   bash scripts/check-eol.sh          # 只检查（默认）
#   bash scripts/check-eol.sh --fix    # 工作区干净时强制按 .gitattributes 重写
#
# 背景：Windows Git 若开启 core.autocrlf=true，会把工作区写成 CRLF；
# WSL Git 没有该配置，会把它们全部视为 modified。.gitattributes 的 eol=lf
# 是权威来源，本脚本用于提交前确认两边一致。
set -euo pipefail

cd "$(dirname "$0")/.."

mode="${1:-check}"
mode="${mode#--}"

case "$mode" in
check)
    bad="$(git ls-files --eol | awk '$1 == "i/crlf" || $2 == "w/crlf"')"
    if [ -n "$bad" ]; then
        echo "发现 CRLF 文本文件（索引或工作区）：" >&2
        printf '%s\n' "$bad" | sed 's/^/  /' >&2
        echo >&2
        echo "修复：确认工作区干净后运行 bash scripts/check-eol.sh --fix" >&2
        exit 1
    fi
    echo "OK: 所有文本文件的行尾均为 LF"
    ;;
fix)
    if ! git diff --quiet || ! git diff --cached --quiet; then
        echo "工作区不干净，拒绝自动修复；请先提交或暂存改动。" >&2
        exit 1
    fi
    echo "按 .gitattributes 重写索引与工作区…"
    git add --renormalize .
    git rm --cached -r -q .
    git reset --hard
    echo "完成。可运行 bash scripts/check-eol.sh 复核。"
    ;;
*)
    echo "用法：bash scripts/check-eol.sh [--fix]" >&2
    exit 2
    ;;
esac