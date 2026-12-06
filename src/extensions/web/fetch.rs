//! `web_fetch` 抓取核心：本地正文提取或 Firecrawl 远程抓取。
//!
//! 本地路径负责 SSRF 防护、手动手动重定向、大小限制、编码识别与
//! readability → Markdown 转换；Firecrawl 仅通过 HTTP 调用（不内嵌其代码）。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use encoding_rs::{Encoding, UTF_8};
use reqwest::header::{CONTENT_TYPE, LOCATION};
use serde_json::Value;
use url::Url;

use crate::settings::Settings;
use crate::util::truncate::truncate_chars;

const MAX_REDIRECTS: usize = 5;
const MAX_OUTPUT_CHARS: usize = 50_000;
const CACHE_TTL: Duration = Duration::from_secs(600);
const CACHE_ENTRIES: usize = 32;
const DEFAULT_FIRECRAWL_BASE: &str = "https://api.firecrawl.dev";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchEngine {
    Local,
    Firecrawl,
}

impl FetchEngine {
    pub fn parse(value: Option<&str>) -> anyhow::Result<Self> {
        match value
            .unwrap_or("local")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "local" => Ok(Self::Local),
            "firecrawl" => Ok(Self::Firecrawl),
            other => bail!("未知的 web.fetchEngine：{other}（可选 local、firecrawl）"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Firecrawl => "firecrawl",
        }
    }
}

pub struct FetchConfig {
    pub engine: FetchEngine,
    pub firecrawl_base_url: String,
    pub firecrawl_api_key: Option<String>,
    pub allow_private_hosts: bool,
    pub max_bytes: usize,
    pub max_output_chars: usize,
}

impl FetchConfig {
    pub fn from_settings(settings: &Settings) -> anyhow::Result<Self> {
        let web = settings.web.clone().unwrap_or_default();
        Ok(Self {
            engine: FetchEngine::parse(web.fetch_engine.as_deref())?,
            firecrawl_base_url: web
                .firecrawl_base_url
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var("FIRECRAWL_BASE_URL").ok())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_FIRECRAWL_BASE.to_string()),
            firecrawl_api_key: std::env::var("FIRECRAWL_API_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty()),
            allow_private_hosts: web.allow_private_hosts.unwrap_or(false),
            max_bytes: web
                .max_bytes
                .unwrap_or(5 * 1024 * 1024)
                .clamp(64 * 1024, 32 * 1024 * 1024),
            max_output_chars: MAX_OUTPUT_CHARS,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub url: String,
    pub title: Option<String>,
    pub markdown: String,
    pub status: u16,
    pub content_type: String,
    pub truncated: bool,
}

struct CacheEntry {
    at: Instant,
    page: FetchedPage,
}

pub struct WebFetcher {
    client: reqwest::Client,
    config: FetchConfig,
    timeout: Duration,
    user_agent: String,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl WebFetcher {
    pub fn new(
        client: reqwest::Client,
        config: FetchConfig,
        timeout: Duration,
        user_agent: String,
    ) -> Self {
        Self {
            client,
            config,
            timeout,
            user_agent,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// 响应体字节上限，搜索后端复用。
    pub fn max_bytes(&self) -> usize {
        self.config.max_bytes
    }

    /// 构建固定 DNS 解析结果的客户端，消除校验与连接之间的重绑定窗口。
    fn pinned_client(&self, host: &str, addrs: &[SocketAddr]) -> anyhow::Result<reqwest::Client> {
        crate::util::tls::client_builder()
            .timeout(self.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(self.user_agent.clone())
            .resolve_to_addrs(host, addrs)
            .build()
            .context("构建固定 DNS 解析的 HTTP 客户端失败")
    }

    /// 抓取并转换页面。`engine` 为 `None` 时使用配置默认值。
    pub async fn fetch(
        &self,
        raw_url: &str,
        engine: Option<FetchEngine>,
    ) -> anyhow::Result<FetchedPage> {
        let url = parse_http_url(raw_url)?;
        let engine = engine.unwrap_or(self.config.engine);
        let cache_key = format!("{}:{}", engine.label(), url);

        if let Some(page) = self.cache_get(&cache_key) {
            return Ok(page);
        }

        let page = match engine {
            FetchEngine::Local => self.fetch_local(url).await?,
            FetchEngine::Firecrawl => self.fetch_firecrawl(url.as_str()).await?,
        };

        self.cache_put(cache_key, page.clone());
        Ok(page)
    }

    fn cache_get(&self, key: &str) -> Option<FetchedPage> {
        let cache = self.cache.lock().ok()?;
        let entry = cache.get(key)?;
        if entry.at.elapsed() > CACHE_TTL {
            return None;
        }
        Some(entry.page.clone())
    }

    fn cache_put(&self, key: String, page: FetchedPage) {
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        if cache.len() >= CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            CacheEntry {
                at: Instant::now(),
                page,
            },
        );
    }

    async fn fetch_local(&self, url: Url) -> anyhow::Result<FetchedPage> {
        let original = url.to_string();
        let mut current = url;
        for _ in 0..=MAX_REDIRECTS {
            // 先解析并校验，再把结果固定到本次连接，避免校验与连接之间的
            // DNS 重绑定（TOCTOU）。
            let addrs = resolve_and_validate(&current, self.config.allow_private_hosts).await?;
            let pinned = if addrs.is_empty() {
                None
            } else {
                let host = current.host_str().context("URL 缺少主机名")?;
                Some(self.pinned_client(host, &addrs)?)
            };
            let client = pinned.as_ref().unwrap_or(&self.client);

            let response = client
                .get(current.clone())
                .send()
                .await
                .with_context(|| format!("请求失败：{current}"))?;
            let status = response.status();

            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .with_context(|| format!("重定向缺少 Location：{current}"))?;
                let next = current
                    .join(location)
                    .with_context(|| format!("无效的重定向地址：{location}"))?;
                // 复用初始 URL 的校验：协议、主机名与内嵌凭据。
                current = parse_http_url(next.as_str())?;
                continue;
            }

            if !status.is_success() {
                bail!("HTTP {}：{}", status.as_u16(), current);
            }

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let (body, truncated) = read_body(response, self.config.max_bytes).await?;
            return self.build_page(current, status.as_u16(), content_type, body, truncated);
        }
        bail!("重定向次数过多（超过 {MAX_REDIRECTS} 次）：{original}")
    }

    fn build_page(
        &self,
        url: Url,
        status: u16,
        content_type: String,
        body: Vec<u8>,
        truncated: bool,
    ) -> anyhow::Result<FetchedPage> {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        if mime == "application/pdf" || body.starts_with(b"%PDF") {
            bail!(
                "该地址是 PDF，请设置 web.fetchEngine = \"firecrawl\"（或环境变量 FIRECRAWL_API_KEY）后再抓取"
            );
        }

        if mime.starts_with("image/") {
            bail!("该地址是图片，请使用 read 工具读取本地图片");
        }

        let (title, markdown) =
            if mime.is_empty() || mime.contains("html") || mime == "application/xhtml+xml" {
                let html = decode_body(&body, &content_type);
                extract_article(html, url.as_str())
            } else if is_textual(&mime) {
                (None, decode_body(&body, &content_type))
            } else {
                bail!("不支持的响应类型：{mime}（仅支持 HTML、纯文本、JSON、XML）");
            };

        let (markdown, output_truncated) = truncate_chars(&markdown, self.config.max_output_chars);
        Ok(FetchedPage {
            url: url.to_string(),
            title,
            markdown,
            status,
            content_type,
            truncated: truncated || output_truncated,
        })
    }

    async fn fetch_firecrawl(&self, url: &str) -> anyhow::Result<FetchedPage> {
        let base = self.config.firecrawl_base_url.trim_end_matches('/');
        let endpoint = if base.ends_with("/v1") || base.ends_with("/v2") {
            format!("{base}/scrape")
        } else {
            format!("{base}/v2/scrape")
        };

        let mut request = self.client.post(endpoint).json(&serde_json::json!({
            "url": url,
            "formats": ["markdown"],
            "onlyMainContent": true,
        }));
        if let Some(key) = self.config.firecrawl_api_key.as_deref()
            && !key.is_empty()
        {
            request = request.bearer_auth(key);
        }

        let response = request
            .send()
            .await
            .with_context(|| format!("Firecrawl 请求失败：{url}"))?;
        let status = response.status();
        let raw = read_text_capped(response, self.config.max_bytes)
            .await
            .unwrap_or_default();
        if !status.is_success() {
            bail!(
                "Firecrawl HTTP {}：{}",
                status.as_u16(),
                truncate_error(&raw)
            );
        }

        let json: Value = serde_json::from_str(&raw)
            .with_context(|| format!("Firecrawl 返回了无效 JSON：{}", truncate_error(&raw)))?;
        if json.get("success").and_then(Value::as_bool) == Some(false) {
            bail!(
                "Firecrawl 抓取失败：{}",
                json.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误")
            );
        }

        let data = json.get("data").unwrap_or(&json);
        let markdown = data
            .get("markdown")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let title = data
            .pointer("/metadata/title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let source_url = data
            .pointer("/metadata/sourceURL")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(url)
            .to_string();
        let (markdown, truncated) = truncate_chars(&markdown, self.config.max_output_chars);

        Ok(FetchedPage {
            url: source_url,
            title,
            markdown,
            status: status.as_u16(),
            content_type: "text/markdown".to_string(),
            truncated,
        })
    }
}

/// 解析并校验初始 URL（仅 http/https，禁止内嵌凭据）。
fn parse_http_url(raw: &str) -> anyhow::Result<Url> {
    let url = Url::parse(raw.trim()).with_context(|| format!("无效的 URL：{raw}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("仅支持 http/https URL：{raw}");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("URL 不能包含用户名或密码");
    }
    if url.host_str().is_none() {
        bail!("URL 缺少主机名：{raw}");
    }
    Ok(url)
}

/// 解析主机并校验全部地址，返回用于固定解析的地址列表。
///
/// - `allow_private` 为真时不做限制（返回空列表，使用共享客户端）。
/// - 主机本身是 IP 字面量时不存在 DNS 重绑定，也返回空列表。
async fn resolve_and_validate(url: &Url, allow_private: bool) -> anyhow::Result<Vec<SocketAddr>> {
    if allow_private {
        return Ok(Vec::new());
    }
    let host = url.host_str().context("URL 缺少主机名")?;
    let port = url.port_or_known_default().unwrap_or(80);

    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            bail!("拒绝访问内网/保留地址：{host}");
        }
        return Ok(Vec::new());
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("无法解析主机名：{host}"))?
        .collect();
    if addrs.is_empty() {
        bail!("无法解析主机名：{host}");
    }
    for addr in &addrs {
        if is_blocked_ip(addr.ip()) {
            bail!("拒绝访问内网/保留地址：{host} -> {}", addr.ip());
        }
    }
    Ok(addrs)
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                // 198.18.0.0/15 常被 Clash/TUN 等用作 fake-IP，不视为内网。
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                // 2001:db8::/32 文档保留段（is_documentation 尚未稳定）。
                || (v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8)
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| is_blocked_ip(IpAddr::V4(mapped)))
        }
    }
}

pub(crate) async fn read_body(
    mut response: reqwest::Response,
    max: usize,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            let remaining = max.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, truncated))
}

/// 有上限地读取响应体并按 UTF-8（有损）解码，供 Firecrawl 与搜索后端复用。
pub(crate) async fn read_text_capped(
    response: reqwest::Response,
    max: usize,
) -> anyhow::Result<String> {
    let (body, _) = read_body(response, max).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn is_textual(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/xml"
        || mime.ends_with("+xml")
        || mime == "application/javascript"
        || mime == "application/x-javascript"
}

/// 按 Content-Type 或 HTML `<meta charset>` 解码；缺失时按 UTF-8。
fn decode_body(bytes: &[u8], content_type: &str) -> String {
    let label = charset_from_content_type(content_type).or_else(|| charset_from_html(bytes));
    let encoding = label
        .as_deref()
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .unwrap_or(UTF_8);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

fn charset_from_content_type(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim_matches(['"', '\'']).trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn charset_from_html(bytes: &[u8]) -> Option<String> {
    /// 解析 `charset` 之后的标签：允许空白与单/双引号，
    /// 兼容 `<meta charset="gbk">` 与 `<meta http-equiv=... content="text/html; charset=gbk">`。
    fn parse_label(rest: &str) -> Option<String> {
        let mut chars = rest.chars().peekable();
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some('=') {
            return None;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let quote = match chars.peek() {
            Some('"') | Some('\'') => chars.next(),
            _ => None,
        };
        let label: String = match quote {
            Some(q) => chars.take_while(|c| *c != q).collect(),
            None => chars
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect(),
        };
        let label = label.trim();
        (!label.is_empty()).then(|| label.to_string())
    }

    let head = &bytes[..bytes.len().min(4096)];
    let ascii = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut search_start = 0;
    // 只看 <meta ...> 标签，避免把脚本里的 "charset = 'fake'" 当成编码。
    while let Some(rel) = ascii[search_start..].find("<meta") {
        let start = search_start + rel;
        let Some(end_rel) = ascii[start..].find('>') else {
            break;
        };
        let end = start + end_rel;
        let tag = &ascii[start..end];
        if let Some(charset_rel) = tag.find("charset")
            && let Some(label) = parse_label(&tag[charset_rel + "charset".len()..])
        {
            return Some(label);
        }
        search_start = end + 1;
    }
    None
}

/// readability 提取正文并转 Markdown；失败时回退整页转换。
fn extract_article(html: String, base_url: &str) -> (Option<String>, String) {
    let config = dom_smoothie::Config {
        max_elements_to_parse: 200_000,
        ..Default::default()
    };
    let mut readability =
        match dom_smoothie::Readability::new(html.as_str(), Some(base_url), Some(config)) {
            Ok(readability) => readability,
            Err(_) => return (None, html_to_markdown(&html)),
        };

    match readability.parse() {
        Ok(article) => {
            let title = {
                let title = article.title.trim();
                (!title.is_empty()).then(|| title.to_string())
            };
            let markdown = html_to_markdown(article.content.as_ref());
            if markdown.trim().is_empty() {
                (title, html_to_markdown(&html))
            } else {
                (title, markdown)
            }
        }
        Err(_) => (None, html_to_markdown(&html)),
    }
}

fn html_to_markdown(html: &str) -> String {
    htmd::convert(html).unwrap_or_default()
}

fn truncate_error(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= 200 {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(200).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_and_reserved_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "0.0.0.0",
            "100.64.0.1",
            "192.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_blocked_ip(ip.parse().unwrap()), "{ip} 应被拒绝");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "2606:4700:4700::1111",
            // Clash/TUN fake-IP 段，允许通过代理访问公网。
            "198.18.0.1",
        ] {
            assert!(!is_blocked_ip(ip.parse().unwrap()), "{ip} 应被允许");
        }
    }

    #[test]
    fn rejects_non_http_and_credentials() {
        assert!(parse_http_url("ftp://example.com").is_err());
        assert!(parse_http_url("file:///etc/passwd").is_err());
        assert!(parse_http_url("https://user:pass@example.com").is_err());
        assert!(parse_http_url("https://example.com/path").is_ok());
    }

    #[test]
    fn extracts_article_and_drops_navigation() {
        let html = r#"<html><head><title>测试标题</title>
            <script>var secret = "noise";</script></head>
            <body><nav>导航菜单</nav>
            <article><h1>正文标题</h1><p>这是正文内容，包含足够多的文字用于 readability 判断。
            第二句话继续补充细节，使正文长度超过阈值。</p><p>第三段。</p></article>
            <footer>页脚</footer></body></html>"#;
        let (title, markdown) = extract_article(html.to_string(), "https://example.com/post");
        assert_eq!(title.as_deref(), Some("测试标题"));
        assert!(markdown.contains("正文内容"));
        assert!(!markdown.contains("导航菜单"));
        assert!(!markdown.contains("secret"));
    }

    #[test]
    fn decodes_charset_from_content_type_and_meta() {
        let utf8 = "中文".as_bytes();
        assert_eq!(decode_body(utf8, "text/html; charset=utf-8"), "中文");

        let gbk_bytes = [0xd6, 0xd0, 0xce, 0xc4]; // “中文” GBK 编码
        for meta in [
            "<meta charset=gbk><p>",
            "<meta charset=\"gbk\"><p>",
            "<meta charset='gbk'><p>",
            "<meta charset = \"gbk\" ><p>",
            "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=gbk\"><p>",
        ] {
            let mut html = meta.as_bytes().to_vec();
            html.extend_from_slice(&gbk_bytes);
            let decoded = decode_body(&html, "text/html");
            assert!(decoded.contains("中文"), "failed for {meta}: {decoded}");
        }
    }

    #[test]
    fn charset_from_html_ignores_unrelated_words() {
        let html = b"<script>var charset = 'fake';</script><meta charset=\"gbk\">";
        assert_eq!(charset_from_html(html).as_deref(), Some("gbk"));
    }

    #[test]
    fn truncates_output_at_char_boundary() {
        let (text, truncated) = truncate_chars("中文abc", 3);
        assert_eq!(text, "中文a");
        assert!(truncated);
        let (text, truncated) = truncate_chars("short", 10);
        assert_eq!(text, "short");
        assert!(!truncated);
    }

    #[test]
    fn engine_parsing() {
        assert_eq!(FetchEngine::parse(None).unwrap(), FetchEngine::Local);
        assert_eq!(
            FetchEngine::parse(Some("Firecrawl")).unwrap(),
            FetchEngine::Firecrawl
        );
        assert!(FetchEngine::parse(Some("browser")).is_err());
    }

    #[tokio::test]
    async fn resolve_and_validate_blocks_loopback_unless_allowed() {
        let url = Url::parse("http://127.0.0.1:1/").unwrap();
        let err = resolve_and_validate(&url, false).await.unwrap_err();
        assert!(err.to_string().contains("内网/保留地址"), "{err}");

        // 显式放行时不返回固定地址，改走共享客户端。
        assert!(resolve_and_validate(&url, true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn redirect_with_embedded_credentials_is_rejected() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let response = "HTTP/1.1 302 Found\r\n\
                            Location: http://user:pass@127.0.0.1/secret\r\n\
                            Content-Length: 0\r\n\r\n";
            let _ = socket.write_all(response.as_bytes()).await;
        });

        let config = FetchConfig {
            engine: FetchEngine::Local,
            firecrawl_base_url: DEFAULT_FIRECRAWL_BASE.to_string(),
            firecrawl_api_key: None,
            allow_private_hosts: true,
            max_bytes: 1024,
            max_output_chars: 1024,
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let fetcher = WebFetcher::new(
            client,
            config,
            Duration::from_secs(5),
            "rab-test".to_string(),
        );

        let url = Url::parse(&format!("http://{addr}/")).unwrap();
        let err = fetcher.fetch_local(url).await.unwrap_err();
        assert!(err.to_string().contains("用户名或密码"), "{err}");
    }

    fn test_fetcher(config: FetchConfig) -> WebFetcher {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        WebFetcher::new(
            client,
            config,
            Duration::from_secs(5),
            "rab-test".to_string(),
        )
    }

    fn local_config(max_bytes: usize) -> FetchConfig {
        FetchConfig {
            engine: FetchEngine::Local,
            firecrawl_base_url: DEFAULT_FIRECRAWL_BASE.to_string(),
            firecrawl_api_key: None,
            allow_private_hosts: true,
            max_bytes,
            max_output_chars: 4096,
        }
    }

    async fn serve_responses(responses: Vec<&'static str>) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn local_fetch_follows_redirect_and_converts_html() {
        let port = serve_responses(vec![
            "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
             <html><body><p>hello redirect</p></body></html>",
        ])
        .await;

        let fetcher = test_fetcher(local_config(64 * 1024));
        let page = fetcher
            .fetch_local(Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap())
            .await
            .unwrap();
        assert!(page.url.ends_with("/final"), "url={}", page.url);
        assert!(
            page.markdown.contains("hello redirect"),
            "{}",
            page.markdown
        );
    }

    #[tokio::test]
    async fn local_fetch_caps_body_at_max_bytes() {
        let port = serve_responses(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n\
             01234567890123456789",
        ])
        .await;

        let fetcher = test_fetcher(local_config(8));
        let page = fetcher
            .fetch_local(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap())
            .await
            .unwrap();
        assert!(page.truncated);
        assert_eq!(page.markdown, "01234567");
    }

    #[tokio::test]
    async fn local_fetch_rejects_too_many_redirects() {
        let redirect = "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n";
        let port = serve_responses(vec![redirect; 6]).await;

        let fetcher = test_fetcher(local_config(64 * 1024));
        let err = fetcher
            .fetch_local(Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("重定向次数过多"), "{err}");
    }

    #[tokio::test]
    async fn firecrawl_response_is_parsed_and_bounded() {
        let port = serve_responses(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
             {\"success\":true,\"data\":{\"markdown\":\"# hi\",\"metadata\":{\"title\":\"T\",\"sourceURL\":\"https://example.com/x\"}}}",
        ])
        .await;

        let config = FetchConfig {
            engine: FetchEngine::Firecrawl,
            firecrawl_base_url: format!("http://127.0.0.1:{port}"),
            firecrawl_api_key: None,
            allow_private_hosts: true,
            max_bytes: 64 * 1024,
            max_output_chars: 4096,
        };
        let fetcher = test_fetcher(config);
        let page = fetcher
            .fetch_firecrawl("https://example.com/x")
            .await
            .unwrap();
        assert_eq!(page.title.as_deref(), Some("T"));
        assert_eq!(page.markdown, "# hi");
        assert_eq!(page.url, "https://example.com/x");
    }

    #[tokio::test]
    async fn firecrawl_empty_source_url_falls_back_to_request_url() {
        let port = serve_responses(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
             {\"success\":true,\"data\":{\"markdown\":\"# hi\",\"metadata\":{\"title\":\"T\",\"sourceURL\":\"  \"}}}",
        ])
        .await;

        let config = FetchConfig {
            engine: FetchEngine::Firecrawl,
            firecrawl_base_url: format!("http://127.0.0.1:{port}"),
            firecrawl_api_key: None,
            allow_private_hosts: true,
            max_bytes: 64 * 1024,
            max_output_chars: 4096,
        };
        let fetcher = test_fetcher(config);
        let page = fetcher
            .fetch_firecrawl("https://example.com/x")
            .await
            .unwrap();
        assert_eq!(page.url, "https://example.com/x");
    }
}
