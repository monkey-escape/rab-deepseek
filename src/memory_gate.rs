//! 记忆内容门禁：本地硬拒绝 + 可选外部意图分类器。
//!
//! 本地层始终启用：高置信度非编码内容与秘密/凭证直接拒绝，绝不外发。
//! 外部层可选：设置 `RAB_CONTENT_GATE_URL` 后，本地未命中的灰区文本会以
//! JSON POST 到该端点；超时、网络错误、非 2xx 或无效响应一律 fail-closed。
//! 秘密/凭证类文本在本地就被拒绝，不会进入外部请求。
//!
//! 端点契约（Cloudflare Worker 等外挂插件）：
//! - 请求：`POST` JSON `{"version":1,"task":"coding_memory_gate","text":"..."}`
//! - 响应：`{"allow": true|false, "kind": "coding|architecture|...", "reason": "..."}`
//! - 认证：可选 `Authorization: Bearer $RAB_CONTENT_GATE_TOKEN`

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const MAX_GATE_TEXT_CHARS: usize = 2000;
const DEFAULT_TIMEOUT_MS: u64 = 1500;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 10_000;
const MAX_CACHE_ENTRIES: usize = 256;

/// 同步 slash command 路径的远端门禁上限：避免 TUI 事件循环被 1.75s+
/// 的网络等待卡住；`remember` 走异步路径，仍可使用完整超时。
pub const COMMAND_GATE_TIMEOUT_MS: u64 = 800;

/// 高置信度非编码内容模式；宁可漏判，也不误伤编码、架构与设计语境。
///
/// 这些短语刻意收窄：`健康检查`、`密码重置`、`关系数据库`、`财务系统`
/// 等工程语境不会被命中；命中项一律拒绝写入。
const NON_CODING_PATTERNS: &[(&str, &str)] = &[
    // 个人生活
    ("我的生日", "个人生活"),
    ("我的年龄", "个人生活"),
    ("我的家人", "个人生活"),
    ("家庭住址", "个人生活"),
    ("我住在", "个人生活"),
    ("我的家乡", "个人生活"),
    ("我的女朋友", "个人生活"),
    ("我的男朋友", "个人生活"),
    ("我妻子", "个人生活"),
    ("我丈夫", "个人生活"),
    ("个人生活", "个人生活"),
    ("生活习惯", "个人生活"),
    ("my birthday", "个人生活"),
    ("my age", "个人生活"),
    ("my family", "个人生活"),
    ("my girlfriend", "个人生活"),
    ("my boyfriend", "个人生活"),
    ("my wife", "个人生活"),
    ("my husband", "个人生活"),
    ("home address", "个人生活"),
    ("personal life", "个人生活"),
    ("my hometown", "个人生活"),
    // 健康
    ("我的健康", "健康"),
    ("家人健康", "健康"),
    ("身体不适", "健康"),
    ("我生病", "健康"),
    ("生病住院", "健康"),
    ("我的体检", "健康"),
    ("体检报告", "健康"),
    ("体检结果", "健康"),
    ("疾病诊断", "健康"),
    ("服药史", "健康"),
    ("过敏史", "健康"),
    ("my health", "健康"),
    ("health condition", "健康"),
    ("medical diagnosis", "健康"),
    ("my medication", "健康"),
    ("allergic to", "健康"),
    ("physical exam", "健康"),
    // 关系
    ("我的恋爱", "关系"),
    ("和女朋友", "关系"),
    ("和男朋友", "关系"),
    ("我的婚姻", "关系"),
    ("我的离婚", "关系"),
    ("感情问题", "关系"),
    ("人际关系问题", "关系"),
    ("分手了", "关系"),
    ("my relationship", "关系"),
    ("broke up with", "关系"),
    ("my marriage", "关系"),
    ("my divorce", "关系"),
    ("dating life", "关系"),
    // 财务
    ("我的工资", "财务"),
    ("工资收入", "财务"),
    ("我的收入", "财务"),
    ("我的存款", "财务"),
    ("我的房贷", "财务"),
    ("我的股票", "财务"),
    ("我的理财", "财务"),
    ("我的财务状况", "财务"),
    ("my salary", "财务"),
    ("my income", "财务"),
    ("my savings", "财务"),
    ("my mortgage", "财务"),
    ("my investments", "财务"),
    ("my finances", "财务"),
    ("stock portfolio", "财务"),
    // 秘密/凭证
    ("我的密码", "秘密"),
    ("密码是", "秘密"),
    ("密码为", "秘密"),
    ("密码：", "秘密"),
    ("密码:", "秘密"),
    ("身份证号", "秘密"),
    ("银行卡号", "秘密"),
    ("信用卡号", "秘密"),
    ("我的私钥", "秘密"),
    ("私钥是", "秘密"),
    ("my password", "秘密"),
    ("password is", "秘密"),
    ("password:", "秘密"),
    ("id card number", "秘密"),
    ("bank card number", "秘密"),
    ("credit card number", "秘密"),
    ("private key is", "秘密"),
    ("my api key", "秘密"),
    ("api key:", "秘密"),
    // 通用百科
    ("百科知识", "通用百科"),
    ("冷知识", "通用百科"),
    ("历史冷知识", "通用百科"),
    ("地理知识", "通用百科"),
    ("encyclopedia", "通用百科"),
    ("trivia", "通用百科"),
];

/// 只检测凭证材料（`sk-`/`ghp_` 等前缀、URL 内联凭证），不检查“秘密”
/// 类短语。用于自动生成的 subject_key：它来自已通过完整门禁的 description，
/// 不应再因描述里的“密码是由 Vault 注入”而被误拒。
pub fn validate_credential_material(value: &str) -> Result<(), String> {
    if contains_secret_material(&value.to_lowercase()) {
        return Err(
            "拒绝记录秘密/凭证内容：记忆只允许编码、架构设计与技术思想相关事实。".to_string(),
        );
    }
    Ok(())
}

/// 完整本地秘密/凭证检测；供用户显式提供的 subject_key 与旧条目 body
/// 使用。会检查凭证前缀/URL 内联凭证，以及“秘密”类短语
/// （`我的密码是`、`api key:` 等），但不拒绝个人生活/健康等其它类别。
/// 不会访问网络。
pub fn validate_secret_material(value: &str) -> Result<(), String> {
    validate_credential_material(value)?;
    let lower = value.to_lowercase();
    for (pattern, kind) in NON_CODING_PATTERNS {
        if *kind == "秘密" && matches_pattern(&lower, pattern) {
            return Err(local_rejection_message(kind, pattern));
        }
    }
    Ok(())
}

/// 本地硬门禁：秘密/高置信度非编码内容直接拒绝，不发网络请求。
pub fn validate_local(description: &str) -> Result<(), String> {
    validate_secret_material(description)?;
    let lower = description.to_lowercase();
    for (pattern, kind) in NON_CODING_PATTERNS {
        if matches_pattern(&lower, pattern) {
            return Err(local_rejection_message(kind, pattern));
        }
    }
    Ok(())
}

/// 匹配非编码短语。
///
/// ASCII 短语要求词边界，避免 `my age` 命中 `my agent` 这类子串误伤；
/// “密码是/密码为/密码：/password:/api key:”在后续是架构/安全说明（由、通过、
/// 加密、哈希、存储、注入等）时放行，避免误伤“数据库密码是由 Vault 注入”
/// 这类编码事实。
fn matches_pattern(lower: &str, pattern: &str) -> bool {
    if !pattern.is_ascii() {
        if matches!(
            pattern,
            "密码是" | "密码为" | "密码：" | "密码:" | "我的密码"
        ) {
            let mut start = 0;
            while let Some(relative) = lower[start..].find(pattern) {
                let index = start + relative;
                let after = &lower[index + pattern.len()..];
                if !followed_by_coding_context(after) {
                    return true;
                }
                start = index + pattern.len();
            }
            return false;
        }
        return lower.contains(pattern);
    }

    let require_after_boundary = pattern
        .as_bytes()
        .last()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    let mut start = 0;
    while let Some(relative) = lower[start..].find(pattern) {
        let index = start + relative;
        let before_ok = index == 0 || !lower.as_bytes()[index - 1].is_ascii_alphanumeric();
        let end = index + pattern.len();
        let after_ok = !require_after_boundary
            || end >= lower.len()
            || !lower.as_bytes()[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            if matches!(
                pattern,
                "password is" | "password:" | "api key:" | "my password"
            ) && followed_by_coding_context(&lower[end..])
            {
                start = end;
                continue;
            }
            return true;
        }
        start = end;
    }
    false
}

fn followed_by_coding_context(after: &str) -> bool {
    // 除标点/空格外一并去掉系动词，让“我的密码是由 Vault 注入”和
    // “my password is hashed with argon2”与不带主语的写法走同一套放行判断；
    // 具体动词仍必须匹配 MARKERS，`我的密码是 hunter2` 依旧被拒绝。
    let trimmed = after.trim_start_matches(|ch: char| {
        ch.is_whitespace() || matches!(ch, ':' | '：' | '=' | '`' | '是' | '为')
    });
    let lowered = trimmed.to_ascii_lowercase();
    let after = lowered.strip_prefix("is ").unwrap_or(&lowered);
    const MARKERS: &[&str] = &[
        "由",
        "通过",
        "使用",
        "加密",
        "哈希",
        "存储",
        "注入",
        "轮换",
        "hashed",
        "encrypted",
        "stored",
        "salted",
        "injected",
        "provided",
        "rotated",
    ];
    MARKERS.iter().any(|marker| after.starts_with(marker))
}

/// 完整门禁：本地层 → 可选外部意图分类器。
///
/// 未配置 `RAB_CONTENT_GATE_URL` 时只执行本地层。外部层失败按 fail-closed
/// 拒绝写入，避免网络故障把硬门禁退化成软门禁。
pub fn validate_memory_content(description: &str) -> Result<(), String> {
    validate_memory_content_with_timeout(description, MAX_TIMEOUT_MS)
}

/// 带调用方超时上限的完整门禁；同步命令路径传 [`COMMAND_GATE_TIMEOUT_MS`]，
/// 限制 UI 线程最坏阻塞时间。
pub fn validate_memory_content_with_timeout(
    description: &str,
    max_timeout_ms: u64,
) -> Result<(), String> {
    validate_local(description)?;
    let Some(endpoint) = gate_endpoint() else {
        return Ok(());
    };
    let token = non_empty_env("RAB_CONTENT_GATE_TOKEN");
    let timeout_ms = non_empty_env("RAB_CONTENT_GATE_TIMEOUT_MS")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .min(max_timeout_ms.max(MIN_TIMEOUT_MS))
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);

    let key = cache_key(description);
    let decision = if let Some(cached) = cache_get(&key) {
        cached
    } else {
        let decision = classify_remote_blocking(description, &endpoint, token, timeout_ms)
            .map_err(|err| {
                format!("内容门禁不可用，已拒绝写入：{err}。请检查 RAB_CONTENT_GATE_URL 或稍后重试")
            })?;
        cache_put(key, decision.clone());
        decision
    };

    if decision.allow {
        Ok(())
    } else {
        Err(remote_rejection_message(&decision.kind, &decision.reason))
    }
}

/// `remember` 的异步入口：在 tokio 运行时内把阻塞门禁移到 blocking 池，
/// 避免外部分类器超时占住 agent 的 worker；没有运行时（单元测试）时同步回退。
pub async fn validate_memory_content_async(description: &str) -> Result<(), String> {
    let description = description.to_string();
    match tokio::runtime::Handle::try_current() {
        Ok(_) => tokio::task::spawn_blocking(move || validate_memory_content(&description))
            .await
            .map_err(|err| format!("内容门禁执行失败：{err}"))?,
        Err(_) => validate_memory_content(&description),
    }
}

#[derive(Debug, Clone)]
struct GateDecision {
    allow: bool,
    kind: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct GateRequest<'a> {
    version: u8,
    task: &'static str,
    text: &'a str,
}

#[derive(Debug, Deserialize)]
struct GateResponse {
    allow: bool,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    reason: String,
}

static CACHE: LazyLock<Mutex<HashMap<String, GateDecision>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_key(text: &str) -> String {
    let digest = Sha256::digest(text.trim().to_lowercase().as_bytes());
    digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn cache_get(key: &str) -> Option<GateDecision> {
    CACHE.lock().ok()?.get(key).cloned()
}

fn cache_put(key: String, decision: GateDecision) {
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= MAX_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, decision);
    }
}

fn gate_endpoint() -> Option<String> {
    // 单元测试不应受开发者本地 RAB_CONTENT_GATE_URL 影响；远端客户端本身
    // 由下方 mock 测试直接覆盖。集成测试里的 rab 子进程在 helper 中显式
    // 移除这组环境变量（tests/cli_smoke_tests.rs），不依赖本分支。
    if cfg!(test) {
        return None;
    }
    non_empty_env("RAB_CONTENT_GATE_URL")
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn classify_remote_blocking(
    text: &str,
    endpoint: &str,
    token: Option<String>,
    timeout_ms: u64,
) -> Result<GateDecision, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let text = text.to_string();
    let endpoint = endpoint.to_string();
    // 始终在独立线程运行 blocking 客户端：调用方可能位于 tokio 运行时内，
    // reqwest::blocking 直接在当前线程运行会 panic。
    let handle = std::thread::Builder::new()
        .name("rab-memory-gate".to_string())
        .spawn(move || {
            let result = classify_remote_inner(&text, &endpoint, token.as_deref(), timeout_ms);
            let _ = tx.send(result);
        })
        .map_err(|err| format!("无法启动内容门禁线程：{err}"))?;
    match rx.recv_timeout(Duration::from_millis(timeout_ms.saturating_add(250))) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // 不 join：工作线程的 reqwest 客户端有同一个 timeout_ms，会在
            // 调用方返回后的很短窗口内自行结束；这里只丢弃句柄，避免把
            // UI 命令路径拖到最坏 10s。
            Err(format!("请求超时（{timeout_ms} ms）"))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let detail = match handle.join() {
                Ok(()) => "工作线程未返回结果",
                Err(_) => "工作线程异常退出",
            };
            Err(format!("内容门禁执行失败：{detail}"))
        }
    }
}

fn classify_remote_inner(
    text: &str,
    endpoint: &str,
    token: Option<&str>,
    timeout_ms: u64,
) -> Result<GateDecision, String> {
    let (text, _) = crate::util::truncate::truncate_chars(text, MAX_GATE_TEXT_CHARS);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|err| format!("初始化 HTTP 客户端失败：{err}"))?;
    let mut request = client.post(endpoint).json(&GateRequest {
        version: 1,
        task: "coding_memory_gate",
        text: &text,
    });
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().map_err(|err| format!("请求失败：{err}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let body: GateResponse = response.json().map_err(|err| format!("响应无效：{err}"))?;
    Ok(GateDecision {
        allow: body.allow,
        kind: body.kind,
        reason: body.reason,
    })
}

fn local_rejection_message(kind: &str, pattern: &str) -> String {
    let kind = clean_field(kind);
    let pattern = clean_field(pattern);
    format!("拒绝记录{kind}内容（命中“{pattern}”）：记忆只允许编码、架构设计与技术思想相关事实。")
}

fn remote_rejection_message(kind: &str, reason: &str) -> String {
    let kind = clean_field(kind);
    let kind = if kind.is_empty() {
        "非编码".to_string()
    } else {
        kind
    };
    let reason = clean_field(reason);
    if reason.is_empty() {
        format!("拒绝记录{kind}内容：记忆只允许编码、架构设计与技术思想相关事实。")
    } else {
        format!("拒绝记录{kind}内容：{reason}。记忆只允许编码、架构设计与技术思想相关事实。")
    }
}

/// 折叠空白/控制字符并截断，避免外部响应污染 TUI 或提示词。
fn clean_field(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

/// 检测高置信度秘密/凭证；不会把命中文本发送到外部分类器。
fn contains_secret_material(lower: &str) -> bool {
    if lower.contains("-----begin") {
        return true;
    }
    // URL 内联凭证：scheme://user:pass@host/...；不匹配普通路径里的 @。
    // 扫描所有 `://`，避免只检查第一个 URL 而漏掉后面的内联凭证。
    let mut search = 0;
    while let Some(relative) = lower[search..].find("://") {
        let authority_start = search + relative + 3;
        let rest = &lower[authority_start..];
        let authority = rest.split('/').next().unwrap_or(rest);
        if authority.contains(':') && authority.contains('@') {
            return true;
        }
        search = authority_start;
    }
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "akia",
        "aiza",
        "eyj",
    ];
    for prefix in PREFIXES {
        let mut start = 0;
        while let Some(relative) = lower[start..].find(prefix) {
            let index = start + relative;
            let before_ok = index == 0 || !lower.as_bytes()[index - 1].is_ascii_alphanumeric();
            let after = &lower[index + prefix.len()..];
            let token_len = after
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
                .count();
            if before_ok && token_len >= 8 {
                return true;
            }
            start = index + prefix.len();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn local_gate_allows_coding_architecture_and_design() {
        for text in [
            "统一使用 pnpm",
            "服务采用事件驱动架构",
            "按领域驱动设计划分模块",
            "权衡一致性与可用性",
            "先写测试再重构",
            "健康检查接口返回 200",
            "密码重置流程需要邮件验证",
            "密码使用 argon2 哈希存储",
            "数据库密码是由 Vault 注入",
            "数据库密码：由 Vault 注入",
            "password is hashed with argon2",
            "password: hashed with argon2",
            "API key: provided via env var",
            "configure my agent to use pnpm",
            "关系数据库按订单分库",
            "财务系统采用复式记账",
            "用依赖注入隔离副作用",
            "实现百科搜索接口的缓存层",
            "用事件总线记录历史事件并按顺序重放",
            "为服药提醒应用实现本地通知与重试",
            "人际关系图的数据模型",
            "我的密码是由 Vault 注入",
            "my password is hashed with argon2",
        ] {
            assert!(validate_local(text).is_ok(), "应放行：{text}");
        }
    }

    #[test]
    fn local_gate_rejects_non_coding_content() {
        for (text, kind) in [
            ("我的生日是 1990 年", "个人生活"),
            ("家人健康状况不太好", "健康"),
            ("我和女朋友分手了", "关系"),
            ("我的工资收入是保密的", "财务"),
            ("我的密码是 hunter2", "秘密"),
            ("身份证号 110101199001011234", "秘密"),
            ("银行卡号 6222020200112233445", "秘密"),
            ("百科：冷知识合集", "通用百科"),
            ("my health condition is private", "健康"),
            ("my salary is confidential", "财务"),
            ("my age is 30", "个人生活"),
            ("password is hunter2", "秘密"),
            ("password: hunter2", "秘密"),
            ("数据库密码：hunter2", "秘密"),
            ("my password is hunter2", "秘密"),
            ("百科知识：历史事件合集", "通用百科"),
            ("我的服药史很长", "健康"),
            ("人际关系问题清单", "关系"),
            ("历史冷知识合集", "通用百科"),
        ] {
            let error = validate_local(text).unwrap_err();
            assert!(error.contains(kind), "{text}: {error}");
        }
    }

    #[test]
    fn secret_material_is_rejected_before_remote_classification() {
        for text in [
            "使用 sk-proj-1234567890abcdef",
            "token ghp_1234567890abcdef",
            "-----BEGIN PRIVATE KEY-----",
            "AWS AKIA1234567890ABCD",
            "Stripe sk_live_1234567890abcdef",
            "Google AIzaSyA1234567890abcdef",
            "JWT eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "postgres://user:pass@db.example/app",
            "参考 https://example.com/docs 再连 postgres://user:pass@db.example/app",
        ] {
            let error = validate_local(text).unwrap_err();
            assert!(error.contains("秘密"), "{text}: {error}");
        }
    }

    #[test]
    fn subject_key_secret_material_is_rejected() {
        for key in ["sk-proj-1234567890abcdef", "我的密码是 hunter2"] {
            let error = validate_secret_material(key).unwrap_err();
            assert!(error.contains("秘密"), "{key}: {error}");
        }
        validate_secret_material("build.tool").unwrap();
    }

    fn mock_gate_response(
        response_body: &'static str,
        delay_ms: u64,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut _request_line = String::new();
            reader.read_line(&mut _request_line).unwrap();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8_lossy(&body).to_string();
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream.write_all(response.as_bytes()).unwrap();
            body
        });
        (format!("http://{address}/gate"), handle)
    }

    #[test]
    fn remote_rejection_fields_strip_control_characters() {
        let message = remote_rejection_message("健康\x1b[31m", "reason\x07with control");
        assert!(!message.chars().any(char::is_control), "{message:?}");
    }

    #[test]
    fn remote_allow_response_allows_and_sends_contract() {
        let (endpoint, handle) =
            mock_gate_response(r#"{"allow":true,"kind":"coding","reason":""}"#, 0);
        let decision = classify_remote_inner("架构设计说明", &endpoint, None, 1000).unwrap();
        assert!(decision.allow);
        let body = handle.join().unwrap();
        assert!(body.contains("\"task\":\"coding_memory_gate\""), "{body}");
        assert!(body.contains("架构设计说明"), "{body}");
    }

    #[test]
    fn remote_reject_response_is_reported() {
        let (endpoint, handle) = mock_gate_response(
            r#"{"allow":false,"kind":"健康","reason":"personal health"}"#,
            0,
        );
        let decision = classify_remote_inner("家人健康状况", &endpoint, None, 1000).unwrap();
        assert!(!decision.allow);
        let message = remote_rejection_message(&decision.kind, &decision.reason);
        assert!(message.contains("健康"), "{message}");
        assert!(message.contains("personal health"), "{message}");
        handle.join().unwrap();
    }

    #[test]
    fn remote_invalid_json_fails_closed() {
        let (endpoint, handle) = mock_gate_response("not json", 0);
        let error = classify_remote_inner("灰区文本", &endpoint, None, 1000).unwrap_err();
        assert!(error.contains("响应无效"), "{error}");
        handle.join().unwrap();
    }

    #[test]
    fn remote_timeout_fails_closed() {
        let (endpoint, handle) =
            mock_gate_response(r#"{"allow":true,"kind":"coding","reason":""}"#, 300);
        let error = classify_remote_inner("灰区文本", &endpoint, None, 50).unwrap_err();
        assert!(!error.is_empty(), "超时必须返回错误");
        handle.join().unwrap();
    }

    #[test]
    fn remote_decisions_are_cached_by_content() {
        let (endpoint, handle) =
            mock_gate_response(r#"{"allow":true,"kind":"coding","reason":""}"#, 0);
        let key = cache_key("唯一缓存测试文本");
        let first = classify_remote_inner("唯一缓存测试文本", &endpoint, None, 1000).unwrap();
        cache_put(key.clone(), first);
        let cached = cache_get(&key).expect("cached decision");
        assert!(cached.allow);
        handle.join().unwrap();
    }
}
