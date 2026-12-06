#!/usr/bin/env bash
# 大上下文请求探针：用真实 key 向 DeepSeek 发送不同体积的 chat 请求，
# 验证当前网络/代理能否承载大请求体。
#
# 默认使用真实 key（DEEPSEEK_API_KEY 或 ~/.rab/agent/auth.json），并强制
# max_tokens=1 以压低输出费用；输入 token 仍按实际体积计费，运行前需要 --yes。
#
# 用法：
#   bash scripts/probe-large-upload.sh --sizes 65536,262144,1048576 --yes
#   bash scripts/probe-large-upload.sh                    # 预检，不发请求
#   bash scripts/probe-large-upload.sh --no-auth          # 无鉴权传输测试（返回 401）
#   bash scripts/probe-large-upload.sh --both-protocols --yes
#
# 参数：
#   --url <url>         目标地址（默认 DeepSeek chat completions）
#   --model <id>        模型 id（默认 deepseek-flash）
#   --sizes <list>      逗号分隔的请求体字节数
#   --repeat <n>        每个体积/协议重复次数（默认 1）
#   --timeout <sec>     单次 curl 超时（默认 120）
#   --max-tokens <n>    输出上限（默认 1，压低费用）
#   --both-protocols    同时测试 HTTP/1.1 与 HTTP/2（默认只测 HTTP/1.1，与 rab 一致）
#   --full              使用 8KB～4MB 的完整体积阶梯
#   --no-auth           使用无效 key，只验证传输（期望 401，零费用）
#   --yes               确认发送真实请求（默认只打印预估）
set -u

URL="https://api.deepseek.com/v1/chat/completions"
MODEL="deepseek-flash"
# 默认只测三档，避免误跑全量产生较多输入费用；--full 恢复完整阶梯。
SIZES="65536 262144 1048576"
FULL_SIZES="8192 65536 131072 262144 524288 1048576 2097152 4194304"
REPEAT=1
TIMEOUT=120
MAX_TOKENS=1
USE_AUTH=1
ASSUME_YES=0
BOTH_PROTOCOLS=0

usage() {
    sed -n '2,27p' "$0"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --url) URL="${2:?--url 缺少取值}"; shift 2 ;;
        --model) MODEL="${2:?--model 缺少取值}"; shift 2 ;;
        --sizes) SIZES=$(printf '%s' "${2:?--sizes 缺少取值}" | tr ',' ' '); shift 2 ;;
        --repeat) REPEAT="${2:?--repeat 缺少取值}"; shift 2 ;;
        --timeout) TIMEOUT="${2:?--timeout 缺少取值}"; shift 2 ;;
        --max-tokens) MAX_TOKENS="${2:?--max-tokens 缺少取值}"; shift 2 ;;
        --both-protocols) BOTH_PROTOCOLS=1; shift ;;
        --full) SIZES="$FULL_SIZES"; shift ;;
        --no-auth) USE_AUTH=0; shift ;;
        --yes) ASSUME_YES=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) echo "未知参数：$1" >&2; exit 2 ;;
    esac
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# ── 鉴权 ─────────────────────────────────────────────────────────
auth_args=()
expected_code=200
if [ "$USE_AUTH" = "1" ]; then
    key="${DEEPSEEK_API_KEY:-}"
    if [ -z "$key" ] && [ -f "$HOME/.rab/agent/auth.json" ]; then
        key=$(sed -n 's/.*"key"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$HOME/.rab/agent/auth.json" | head -1)
    fi
    if [ -z "$key" ]; then
        echo "未找到 DeepSeek key：请设置 DEEPSEEK_API_KEY 或写入 ~/.rab/agent/auth.json。" >&2
        echo "只验证传输可加 --no-auth。" >&2
        exit 2
    fi
    auth_args=(-H "Authorization: Bearer $key")
else
    auth_args=(-H "Authorization: Bearer sk-probe-invalid")
    expected_code=401
fi

# ── 协议选择 ─────────────────────────────────────────────────────
if [ "$BOTH_PROTOCOLS" = "1" ]; then
    protos="http1.1 http2"
else
    protos="http1.1"
fi
if [ "$protos" = "http1.1 http2" ] && ! curl -V 2>/dev/null | grep -qi "HTTP2"; then
    protos="http1.1"
    echo "当前 curl 不支持 HTTP/2，只测试 HTTP/1.1。"
fi
proto_count=0
for _ in $protos; do proto_count=$((proto_count + 1)); done

# ── 成本预检 ─────────────────────────────────────────────────────
data_bytes=0
size_count=0
for size in $SIZES; do
    data_bytes=$((data_bytes + size))
    size_count=$((size_count + 1))
done
requests=$((proto_count * size_count * REPEAT))
est_tokens=$(((data_bytes / 4) * proto_count * REPEAT))

if [ "$USE_AUTH" = "1" ]; then
    echo "模型：$MODEL，max_tokens=$MAX_TOKENS，协议：$protos，每档重复 $REPEAT 次"
    echo "估算：约 $requests 次请求，输入 token 总量约 ${est_tokens}（按 4 字节/token 粗估）。"
    echo "这会按 DeepSeek 输入价格产生真实费用。"
    if [ "$ASSUME_YES" != "1" ]; then
        echo "预检完成，未发送请求。确认后加 --yes 再运行。"
        exit 3
    fi
fi

printf '%-12s %-8s %-6s %-4s %-12s %-10s %s\n' \
    size proto http rc time_connect time_total note

transport_failures=0
http_failures=0
total=0

for size in $SIZES; do
    payload="$tmp/payload-${size}.json"
    {
        printf '{"model":"%s","messages":[{"role":"user","content":"' "$MODEL"
        head -c "$size" /dev/zero | tr '\0' 'x'
        printf '"}],"max_tokens":%s,"temperature":0,"stream":false}' "$MAX_TOKENS"
    } >"$payload"

    for proto in $protos; do
        case "$proto" in
            http1.1) proto_arg="--http1.1" ;;
            http2) proto_arg="--http2" ;;
        esac
        attempt=0
        while [ "$attempt" -lt "$REPEAT" ]; do
            attempt=$((attempt + 1))
            total=$((total + 1))
            out=$(curl -sS -o "$tmp/body" \
                --max-time "$TIMEOUT" \
                "$proto_arg" \
                -H "Content-Type: application/json" \
                -H "Expect:" \
                "${auth_args[@]}" \
                --data-binary "@$payload" \
                -w '%{http_code} %{time_connect} %{time_total}' \
                "$URL" 2>"$tmp/err")
            rc=$?
            read -r code tconn ttotal <<<"$out"
            err=$(head -c 160 "$tmp/err" | tr '\n' ' ')
            if [ -n "$err" ]; then
                note="$err"
            elif [ "${code:-}" = "$expected_code" ]; then
                note="ok"
            else
                note=$(head -c 160 "$tmp/body" 2>/dev/null | tr '\n' ' ')
                [ -n "$note" ] || note="unexpected http ${code:-none}"
            fi

            printf '%-12s %-8s %-6s %-4s %-12s %-10s %s\n' \
                "${size}B" "$proto" "${code:-none}" "$rc" "$tconn" "$ttotal" "$note"

            if [ "$rc" -ne 0 ]; then
                transport_failures=$((transport_failures + 1))
            elif [ "${code:-}" != "$expected_code" ]; then
                http_failures=$((http_failures + 1))
            fi
        done
    done
done

echo
echo "汇总：${total} 次请求，${transport_failures} 次传输失败，${http_failures} 次非预期 HTTP 状态。"
if [ "$transport_failures" -gt 0 ]; then
    echo "传输失败通常意味着当前网络/代理无法承载该体积：换节点、直连或降低请求体后再试。"
    exit 1
fi
if [ "$http_failures" -gt 0 ]; then
    echo "传输正常但 HTTP 状态异常：检查模型 id、key 与账户额度。"
    exit 1
fi
echo "所有请求均正常完成（传输与 HTTP 状态均符合预期）。"