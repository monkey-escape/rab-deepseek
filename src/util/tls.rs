//! TLS utilities for building reqwest clients with bundled root certificates.
//!
//! On Android/Termux, `rustls-platform-verifier` requires JNI initialization
//! which is unavailable outside a full Android app. Using `tls_backend_preconfigured()`
//! with a custom `rustls::ClientConfig` avoids the platform verifier entirely.

/// Build a `reqwest::ClientBuilder` that uses Mozilla's bundled root
/// certificates instead of `rustls-platform-verifier`.
///
/// Callers that need to adjust the builder (timeouts, DNS pinning, user agent)
/// should start from this function so the TLS backend stays consistent.
pub fn client_builder() -> reqwest::ClientBuilder {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());

    let config = client_config_builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();

    reqwest::Client::builder().tls_backend_preconfigured(config)
}

/// 进程级 `CryptoProvider`：已安装则复用，否则安装 aws-lc-rs 默认实现。
///
/// rustls 0.23.49 弃用了隐式选择 provider 的 `ClientConfig::builder()`，这里显式完成
/// 同样的事情（包括把 provider 安装为进程默认值），其它直接使用 rustls 的依赖行为不变。
fn crypto_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    use rustls::crypto::CryptoProvider;
    if let Some(provider) = CryptoProvider::get_default() {
        return provider.clone();
    }
    // 并发安装时只有一方成功，失败方直接采用已安装的结果。
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
}

/// 使用进程级 provider 与安全默认协议版本的 `ClientConfig` 构建器。
fn client_config_builder() -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
    rustls::ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs provider supports the default TLS protocol versions")
}

/// Return a shared async client with bundled root certificates.
/// Created once so HTTP/2 connection pools and TLS sessions are reused.
pub fn reqwest_client() -> reqwest::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            client_builder()
                .build()
                .expect("Failed to build reqwest Client with custom TLS config")
        })
        .clone()
}

/// Return a shared `reqwest::blocking::Client` with bundled root certificates
/// (no platform verifier). Created once via `OnceLock` so its internal tokio
/// runtime is never dropped inside an async context.
pub fn blocking_reqwest_client() -> &'static reqwest::blocking::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let mut root_store = rustls::RootCertStore::empty();
        root_store
            .add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());

        let config = client_config_builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();

        reqwest::blocking::Client::builder()
            .tls_backend_preconfigured(config)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("Failed to build blocking reqwest Client with custom TLS config")
    })
}
