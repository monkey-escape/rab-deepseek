#!/usr/bin/env bash
# 更新 rab：拉取 origin、修复行尾、构建并切换安装软链。
#
# 用法：
#   bash scripts/update.sh            # release 构建（默认，日常使用）
#   bash scripts/update.sh --debug    # debug 构建（开发用）
#
# 可覆盖的环境变量：
#   RAB_TARGET_DIR   构建目录，默认 $HOME/rab-target
#   RAB_INSTALL_DIR  安装目录，默认 /usr/local/bin（不可写时退回 $HOME/.local/bin）
#   CARGO            cargo 可执行文件路径
set -euo pipefail

cd "$(dirname "$0")/.."

mode="release"
skip_pull="${RAB_SKIP_PULL:-0}"
for arg in "$@"; do
    case "$arg" in
        --debug) mode="debug" ;;
        --no-pull) skip_pull=1 ;;
        *)
            echo "用法：bash scripts/update.sh [--debug] [--no-pull]" >&2
            exit 2
            ;;
    esac
done

# WSL 非登录 shell 可能没有 ~/.cargo/bin，显式解析。
cargo_bin="${CARGO:-}"
if [ -z "$cargo_bin" ]; then
    if command -v cargo >/dev/null 2>&1; then
        cargo_bin="$(command -v cargo)"
    elif [ -x "$HOME/.cargo/bin/cargo" ]; then
        cargo_bin="$HOME/.cargo/bin/cargo"
    else
        echo "找不到 cargo：请安装 rustup，或设置 CARGO=/path/to/cargo" >&2
        exit 1
    fi
fi

target_dir="${RAB_TARGET_DIR:-$HOME/rab-target}"
# 安装目录：Linux 上 /usr/local/bin 通常可写；macOS / 非 root 环境常不可写，
# 这时退回 $HOME/.local/bin，避免整个更新流程因为软链失败而中断。
if [ -n "${RAB_INSTALL_DIR:-}" ]; then
    install_dir="$RAB_INSTALL_DIR"
elif [ -w /usr/local/bin ]; then
    install_dir=/usr/local/bin
else
    install_dir="$HOME/.local/bin"
    mkdir -p "$install_dir"
fi

# 1) 工作区必须干净，避免把未提交改动卷进构建或拉取。
if ! git diff --quiet || ! git diff --cached --quiet; then
    echo "工作区不干净，拒绝更新；请先提交或 stash。" >&2
    exit 1
fi

branch="$(git rev-parse --abbrev-ref HEAD)"
upstream="$(git rev-parse --abbrev-ref --symbolic-full-name '@{u}' 2>/dev/null || true)"
if [ -z "$upstream" ]; then
    echo "当前分支 $branch 没有 upstream，无法判定拉取目标。" >&2
    exit 1
fi

before="$(git rev-parse --short HEAD)"
if [ "$skip_pull" = "1" ]; then
    echo "跳过拉取（--no-pull / RAB_SKIP_PULL=1）"
else
    echo "拉取 $upstream …"
    # 无凭据时立即失败，而不是挂起等待 SSH 输入。
    if ! GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="ssh -o BatchMode=yes" git fetch --quiet; then
        echo "拉取失败：当前环境没有可用的 git 凭据（SSH key/agent）。" >&2
        echo "请在配置了凭据的环境拉取，或用 --no-pull 仅构建当前代码。" >&2
        exit 1
    fi
    git merge --ff-only --quiet '@{u}'
fi
after="$(git rev-parse --short HEAD)"
if [ "$before" = "$after" ]; then
    echo "代码已是最新（$after）"
else
    echo "代码更新：$before → $after"
fi

# 2) 行尾：在 Windows 侧做过 pull/checkout 后工作区可能又是 CRLF。
if ! bash scripts/check-eol.sh >/dev/null 2>&1; then
    echo "检测到 CRLF，按 .gitattributes 规范化…"
    bash scripts/check-eol.sh --fix
fi

# 3) 构建。
echo "构建 $mode …"
if [ "$mode" = "release" ]; then
    "$cargo_bin" build --release --target-dir "$target_dir"
    binary="$target_dir/release/rab"
else
    "$cargo_bin" build --target-dir "$target_dir"
    binary="$target_dir/debug/rab"
fi

# 4) 安装：只切软链，不替换正在运行的二进制。
if [ ! -d "$install_dir" ]; then
    echo "安装目录不存在：$install_dir" >&2
    exit 1
fi
if [ -w "$install_dir" ]; then
    ln -sfn "$binary" "$install_dir/rab"
    echo "已安装：$install_dir/rab -> $binary"
    case ":$PATH:" in
        *":$install_dir:"*) ;;
        *) echo "提示：$install_dir 不在 PATH 中，请把它加入 PATH。" >&2 ;;
    esac
else
    echo "无写权限，跳过安装。手动执行：ln -sfn $binary $install_dir/rab"
fi

"$binary" --version