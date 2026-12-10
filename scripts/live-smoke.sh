#!/usr/bin/env bash
# 可重复的实况冒烟（会调用 DeepSeek，产生真实费用）。
# 用法：RAB_LIVE=1 RAB_BIN=/path/to/rab scripts/live-smoke.sh
set -euo pipefail

if [[ "${RAB_LIVE:-0}" != "1" ]]; then
    echo "跳过实况冒烟：设置 RAB_LIVE=1 才会调用模型。"
    exit 0
fi

RAB_BIN="${RAB_BIN:-rab}"
if ! command -v "$RAB_BIN" >/dev/null 2>&1; then
    echo "找不到 rab 可执行文件：$RAB_BIN" >&2
    exit 1
fi

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT
cd "$workdir"

failures=0
pass() { echo "PASS: $1"; }
fail() { echo "FAIL: $1" >&2; failures=$((failures + 1)); }

json_text() {
    python3 -c 'import json,sys; print(json.load(sys.stdin).get("text",""))'
}

echo "== 1. 基础对话 =="
if out="$("$RAB_BIN" --thinking off --no-session --json "只回答：OK")"; then
    text="$(printf '%s' "$out" | json_text)"
    [[ "$text" == *OK* ]] && pass "基础对话" || fail "基础对话输出：$text"
else
    fail "基础对话进程失败"
fi

echo "== 2. web_fetch =="
if out="$("$RAB_BIN" --thinking off --no-session "请调用 web_fetch 抓取 https://example.com ，只回答页面标题。")"; then
    [[ "$out" == *"Example Domain"* ]] && pass "web_fetch" || fail "web_fetch 输出：$out"
else
    fail "web_fetch 进程失败"
fi

echo "== 3. 视觉输入 =="
if command -v python3 >/dev/null 2>&1; then
    python3 - <<'PY'
import struct, zlib
w, h = 400, 200
raw = b"".join(b"\x00" + b"".join(bytes((255, 0, 0) if x < 200 else (0, 0, 255)) for x in range(w)) for _ in range(h))
def chunk(t, d):
    c = t + d
    return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xffffffff)
data = b"\x89PNG\r\n\x1a\n"
data += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
data += chunk(b"IDAT", zlib.compress(raw, 9))
data += chunk(b"IEND", b"")
open("vision.png", "wb").write(data)
PY
    if out="$("$RAB_BIN" --thinking off --no-session -i vision.png "这张图左右两半分别是什么颜色？只回答两个颜色词。")"; then
        # macOS 自带 bash 3.2 不支持 ${var,,}，用 tr 转小写。
        lowered="$(printf '%s' "$out" | tr '[:upper:]' '[:lower:]')"
        if [[ "$out" == *红* && "$out" == *蓝* ]] || [[ "$lowered" == *red* && "$lowered" == *blue* ]]; then
            pass "视觉输入"
        else
            fail "视觉输入输出：$out"
        fi
    else
        fail "视觉输入进程失败"
    fi
else
    echo "SKIP: 视觉输入（缺少 python3）"
fi

if (( failures > 0 )); then
    echo "实况冒烟失败：$failures 项" >&2
    exit 1
fi
echo "实况冒烟全部通过。"