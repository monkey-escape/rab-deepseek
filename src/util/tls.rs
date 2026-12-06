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

    let config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();

    reqwest::Client::builder().tls_backend_preconfigured(config)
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

        let config = rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();

        reqwest::blocking::Client::builder()
            .tls_backend_preconfigured(config)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("Failed to build blocking reqwest Client with custom TLS config")
    })
}
