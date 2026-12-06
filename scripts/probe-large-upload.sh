#!/usr/bin/env bash
# 大请求体上传探针：验证当前网络/代理能否承载大上下文请求。
#
# 默认向 DeepSeek chat completions 发送无鉴权的大 JSON（无效 key），
# 预期得到 401。若在高体积出现 bad record mac / 550 / empty reply，
# 说明是传输路径问题，而不是 rab 或 rustls。
#
# 用法：
#   bash scripts/probe-large-upload.sh
#   bash scripts/probe-large-upload.sh --sizes 65536,131072,1048576 --repeat 3
#   bash scripts/probe-large-upload.sh --url https://example.test/upload
#   DEEPSEEK_API_KEY=sk-... bash scripts/probe-large-upload.sh --auth
#
# 参数：
#   --url <url>       目标地址（默认 DeepSeek chat completions）
#   --sizes <list>    逗号分隔的请求体字节数
#   --repeat <n>      每个体积/协议重复次数（默认 1）
#   --timeout <sec>   单次 curl 超时（默认 60）
#   --auth            使用真实 key（DEEPSEEK_API_KEY 或 ~/.rab/agent/auth.json）；
#                     会发送真实 prompt，大体积会产生输入 token 费用
set -u

URL="https://api.deepseek.com/v1/chat/completions"
SIZES="8192 65536 131072 262144 524288 1048576 2097152 4194304"
REPEAT=1
TIMEOUT=60
USE_AUTH=0

usage() {
    sed -n '2,22p' "$0"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --url)
            URL="${2:?--url 缺少取值}"
            shift 2
            ;;
        --sizes)
            SIZES=$(printf '%s' "${2:?--sizes 缺少取值}" | tr ',' ' ')
            shift 2
            ;;
        --repeat)
            REPEAT="${2:?--repeat 缺少取值}"
            shift 2
            ;;
        --timeout)
            TIMEOUT="${2:?--timeout 缺少取值}"
            shift 2
            ;;
        --auth)
            USE_AUTH=1
            shift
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

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

auth_args=()
if [ "$USE_AUTH" = "1" ]; then
    key="${DEEPSEEK_API_KEY:-}"
    if [ -z "$key" ] && [ -f "$HOME/.rab/agent/auth.json" ]; then
        key=$(sed -n 's/.*"key"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$HOME/.rab/agent/auth.json" | head -1)
    fi
    if [ -z "$key" ]; then
        echo "已请求 --auth，但未找到 key（DEEPSEEK_API_KEY 或 ~/.rab/agent/auth.json）。" >&2
        exit 2
    fi
    auth_args=(-H "Authorization: Bearer $key")
    echo "注意：--auth 会发送真实请求；大 prompt 会产生输入 token 费用。"
else
    # 无效 key：服务器会返回 401，但请求体仍会完整上传。
    auth_args=(-H "Authorization: Bearer sk-probe-invalid")
fi

printf '%-12s %-8s %-6s %-4s %-12s %-10s %s\n' \
    size proto http rc time_connect time_total error

protos="http1.1 http2"
if ! curl -V 2>/dev/null | grep -qi "HTTP2"; then
    protos="http1.1"
    echo "当前 curl 不支持 HTTP/2，只测试 HTTP/1.1。"
fi

failures=0
total=0

for size in $SIZES; do
    payload="$tmp/payload-${size}.json"
    {
        printf '{"model":"deepseek-chat","messages":[{"role":"user","content":"'
        head -c "$size" /dev/zero | tr '\0' 'x'
        printf '"}]}'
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
            # 关闭 Expect: 100-continue，强制先完整上传请求体。
            out=$(curl -sS -o /dev/null \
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
            [ -n "$err" ] || err="ok"

            printf '%-12s %-8s %-6s %-4s %-12s %-10s %s\n' \
                "${size}B" "$proto" "${code:-none}" "$rc" "$tconn" "$ttotal" "$err"

            # rc 非 0 是传输失败；550 是代理/网关错误页（上传路径已坏）。
            if [ "$rc" -ne 0 ] || [ "${code:-}" = "550" ]; then
                failures=$((failures + 1))
            fi
        done
    done
done

echo
echo "汇总：${total} 次请求，${failures} 次传输失败（curl 非 0 退出）。"
if [ "$failures" -gt 0 ]; then
    echo "传输失败通常意味着当前网络/代理无法承载该体积，换节点、直连或降低请求体后再试。"
    exit 1
fi
echo "所有体积的上传路径均正常（未出现 TLS/连接层失败）。"